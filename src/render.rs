//! Éléments de rendu communs aux backends : espace (fenêtres + couches) et curseur.

use std::time::Duration;

use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBufferRenderElement,
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            Kind,
        },
        Color32F, ImportAll, ImportMem, Renderer,
    },
    desktop::{
        space::{space_render_elements, SpaceRenderElements},
        Space, Window,
    },
    input::pointer::{CursorImageAttributes, CursorImageStatus},
    output::Output,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_elements,
    utils::{IsAlive, Logical, Point, Scale},
    wayland::compositor::with_states,
};

use crate::cursor::Cursor;

pub const CLEAR_COLOR: Color32F = Color32F::new(0.1, 0.1, 0.1, 1.0);
pub const LOCK_COLOR: Color32F = Color32F::BLACK;

render_elements! {
    pub PointerRenderElement<R> where R: ImportAll + ImportMem;
    Surface = WaylandSurfaceRenderElement<R>,
    Memory = MemoryRenderBufferRenderElement<R>,
}

render_elements! {
    pub OutputRenderElements<R, E> where R: ImportAll + ImportMem;
    Pointer = PointerRenderElement<R>,
    Space = SpaceRenderElements<R, E>,
}

/// Éléments du curseur pour `output`, ou rien si le pointeur est sur un autre écran.
pub fn pointer_elements<R>(
    cursor: &mut Cursor,
    status: &mut CursorImageStatus,
    renderer: &mut R,
    space: &Space<Window>,
    output: &Output,
    pointer: Point<f64, Logical>,
    time: Duration,
) -> Vec<PointerRenderElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let Some(geo) = space.output_geometry(output) else {
        return vec![];
    };
    if !geo.to_f64().contains(pointer) {
        return vec![];
    }
    if let CursorImageStatus::Surface(s) = status {
        if !s.alive() {
            *status = CursorImageStatus::default_named();
        }
    }
    let scale = Scale::from(output.current_scale().fractional_scale());
    let position = pointer - geo.loc.to_f64();

    match status {
        CursorImageStatus::Hidden => vec![],
        CursorImageStatus::Named(icon) => {
            let (buffer, hotspot) = cursor.image(icon.name(), scale.x.ceil() as u32, time);
            let at = (position - hotspot.to_f64()).to_physical(scale);
            MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                at,
                &buffer,
                None,
                None,
                None,
                Kind::Cursor,
            )
            .map(|e| vec![PointerRenderElement::from(e)])
            .unwrap_or_default()
        }
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<std::sync::Mutex<CursorImageAttributes>>()
                    .map(|a| a.lock().unwrap().hotspot)
                    .unwrap_or_default()
            });
            let at = (position - hotspot.to_f64()).to_physical_precise_round(scale);
            render_elements_from_surface_tree(renderer, surface, at, scale, 1.0, Kind::Cursor)
        }
    }
}

/// Verrouillage de session pour un écran : `None` hors verrouillage, sinon la surface de verrouillage
/// de l'écran (qui peut ne pas être arrivée : l'écran reste alors noir).
pub type LockState = Option<Option<WlSurface>>;

/// Curseur au-dessus, puis couches et fenêtres (ou, session verrouillée, la seule surface de verrouillage).
/// Renvoie aussi la couleur de fond.
#[allow(clippy::too_many_arguments)]
pub fn output_elements<R>(
    cursor: &mut Cursor,
    status: &mut CursorImageStatus,
    renderer: &mut R,
    space: &Space<Window>,
    output: &Output,
    pointer: Point<f64, Logical>,
    time: Duration,
    lock: LockState,
) -> (
    Vec<OutputRenderElements<R, WaylandSurfaceRenderElement<R>>>,
    Color32F,
)
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let mut elements: Vec<_> = pointer_elements(cursor, status, renderer, space, output, pointer, time)
        .into_iter()
        .map(OutputRenderElements::from)
        .collect();
    if let Some(surface) = lock {
        if let Some(surface) = surface {
            let scale = Scale::from(output.current_scale().fractional_scale());
            let surface_elements: Vec<WaylandSurfaceRenderElement<R>> =
                render_elements_from_surface_tree(renderer, &surface, (0, 0), scale, 1.0, Kind::Unspecified);
            elements.extend(
                surface_elements
                    .into_iter()
                    .map(|e| OutputRenderElements::from(PointerRenderElement::from(e))),
            );
        }
        return (elements, LOCK_COLOR);
    }
    match space_render_elements::<_, Window, _>(renderer, [space], output, 1.0) {
        Ok(space_elements) => elements.extend(space_elements.into_iter().map(OutputRenderElements::Space)),
        Err(_) => tracing::warn!("écran sans mode : rien à dessiner"),
    }
    (elements, CLEAR_COLOR)
}
