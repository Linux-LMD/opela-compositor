#include "server.hpp"

namespace opela::compositor {

LayerSurface::LayerSurface(Server& server, wlr_layer_surface_v1* surface)
    : server_{server}, surface_{surface} {
  constexpr std::array layers{SceneLayer::Background, SceneLayer::Bottom, SceneLayer::Top,
                              SceneLayer::Overlay};
  const auto index = static_cast<std::size_t>(surface->pending.layer);
  const SceneLayer target = index < layers.size() ? layers[index] : SceneLayer::Top;

  scene_ = wlr_scene_layer_surface_v1_create(server.layer_tree(target), surface);
  scene_->tree->node.data = static_cast<Object*>(this);
  surface->data = this;
  server_.register_layer(this);

  commit_.connect(surface->surface->events.commit, [this](void*) {
    // Ne réarranger que si l'état du client a changé : sinon chaque configure provoque
    // un commit du client, donc un nouveau configure... (boucle infinie).
    const bool changed = surface_->initial_commit || surface_->current.committed != 0;
    if (changed && surface_->output != nullptr) server_.arrange_layers(surface_->output);
    if (interactivity() == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE) {
      server_.release_layer(*this);
    }
  });

  // Un menu (clavier « exclusif ») prend le clavier dès son apparition.
  map_.connect(surface->surface->events.map, [this](void*) {
    if (interactivity() == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE) {
      server_.focus_layer(*this);
    }
    server_.refresh_pointer();
  });
  unmap_.connect(surface->surface->events.unmap, [this](void*) {
    server_.release_layer(*this);
    server_.refresh_pointer();
  });

  // Menus contextuels des clients layer-shell (ex. menu de la barre).
  new_popup_.connect(surface->events.new_popup, [this](wlr_xdg_popup* popup) {
    server_.emplace<XdgPopup>(server_, popup, scene_->tree);
  });

  destroy_.connect(surface->events.destroy, [this](void*) {
    server_.release_layer(*this);
    commit_.disconnect();
    map_.disconnect();
    unmap_.disconnect();
    new_popup_.disconnect();
    destroy_.disconnect();
    wlr_output* output = surface_->output;
    surface_ = nullptr;
    server_.unregister_layer(this);
    if (output != nullptr) server_.arrange_layers(output);
    server_.retire(*this);
  });
}

LayerSurface::~LayerSurface() {
  server_.release_layer(*this);
  server_.unregister_layer(this);
}

}  // namespace opela::compositor
