#include <algorithm>

#include "server.hpp"

namespace opela::compositor {

// ---------------------------------------------------------------- View
View::View(Server& server)
    : server_{server}, tree_{wlr_scene_tree_create(server.layer_tree(SceneLayer::Windows))} {
  tree_->node.data = static_cast<Object*>(this);
  server_.register_view(this);
}

View::~View() {
  server_.unregister_view(this);
  server_.forget_view(this);
  if (tree_ != nullptr) wlr_scene_node_destroy(&tree_->node);
}

// ---------------------------------------------------------------- XdgView
XdgView::XdgView(Server& server, wlr_xdg_toplevel* toplevel) : View{server}, toplevel_{toplevel} {
  wlr_scene_tree* surface_tree = wlr_scene_xdg_surface_create(tree_, toplevel->base);
  toplevel->base->data = surface_tree;  // utilisé par XdgPopup pour trouver son parent

  wlr_surface* surface = toplevel->base->surface;
  map_.connect(surface->events.map, [this](void*) {
    server_.map_view(*this);
    if (toplevel_->requested.maximized) server_.set_maximized(*this, true);
  });
  unmap_.connect(surface->events.unmap, [this](void*) { server_.forget_view(this); });
  commit_.connect(surface->events.commit, [this](void*) {
    if (toplevel_->base->initial_commit) wlr_xdg_toplevel_set_size(toplevel_, 0, 0);
    apply_anchor();
  });
  request_move_.connect(toplevel->events.request_move, [this](wlr_xdg_toplevel_move_event* ev) {
    server_.request_move(*this, ev->serial);
  });
  request_resize_.connect(toplevel->events.request_resize,
                          [this](wlr_xdg_toplevel_resize_event* ev) {
                            server_.request_resize(*this, ev->edges, ev->serial);
                          });
  // Sans réponse à ces requêtes, certains clients restent bloqués.
  request_maximize_.connect(toplevel->events.request_maximize, [this](void*) {
    if (toplevel_->base->surface->mapped) {
      server_.set_maximized(*this, toplevel_->requested.maximized);
    }
    if (toplevel_->base->initialized) wlr_xdg_surface_schedule_configure(toplevel_->base);
  });
  request_fullscreen_.connect(toplevel->events.request_fullscreen, [this](void*) {
    if (toplevel_->base->initialized) wlr_xdg_surface_schedule_configure(toplevel_->base);
  });
  destroy_.connect(toplevel->events.destroy, [this](void*) {
    disconnect_all();
    toplevel_ = nullptr;
    server_.forget_view(this);
    server_.retire(*this);
  });
}

void XdgView::disconnect_all() noexcept {
  map_.disconnect();
  unmap_.disconnect();
  commit_.disconnect();
  destroy_.disconnect();
  request_maximize_.disconnect();
  request_fullscreen_.disconnect();
  request_move_.disconnect();
  request_resize_.disconnect();
}

void XdgView::set_activated(const bool activated) {
  if (toplevel_ != nullptr) {
    wlr_xdg_toplevel_set_activated(toplevel_, activated);
  }
}

wlr_surface* XdgView::surface() const noexcept {
  return toplevel_ != nullptr ? toplevel_->base->surface : nullptr;
}

wlr_box XdgView::geometry() const noexcept {
  wlr_box box{};
  if (toplevel_ != nullptr) {
#if OPELA_WLROOTS_API >= 19
    box = toplevel_->base->geometry;
#else
    wlr_xdg_surface_get_geometry(toplevel_->base, &box);
#endif
  }
  // L'origine de l'arbre de scène est celle de la fenêtre (wlroots compense les ombres).
  box.x = tree_->node.x;
  box.y = tree_->node.y;
  return box;
}

SizeLimits XdgView::size_limits() const noexcept {
  if (toplevel_ == nullptr) return {};
  const auto& state = toplevel_->current;
  return {state.min_width, state.min_height, state.max_width, state.max_height};
}

void XdgView::move_to(int x, int y) {
  anchor_.reset();
  wlr_scene_node_set_position(&tree_->node, x, y);
}

void XdgView::configure(const wlr_box& box) {
  move_to(box.x, box.y);
  if (toplevel_ != nullptr) {
    wlr_xdg_toplevel_set_size(toplevel_, box.width, box.height);
  }
}

void XdgView::begin_resize(std::uint32_t edges) {
  if (toplevel_ == nullptr) return;
  const wlr_box box = geometry();
  anchor_ = Anchor{edges, box.x + box.width, box.y + box.height, 0};
  wlr_xdg_toplevel_set_resizing(toplevel_, true);
}

void XdgView::resize_to(const wlr_box& box) {
  // La position suit au commit du client, quand la nouvelle taille est effective.
  if (toplevel_ != nullptr) wlr_xdg_toplevel_set_size(toplevel_, box.width, box.height);
}

void XdgView::end_resize() {
  if (toplevel_ == nullptr || !anchor_) return;
  anchor_->final_serial = wlr_xdg_toplevel_set_resizing(toplevel_, false);
}

void XdgView::apply_anchor() {
  if (!anchor_) return;
  const wlr_box box = geometry();
  const int x = (anchor_->edges & WLR_EDGE_LEFT) != 0 ? anchor_->right - box.width : box.x;
  const int y = (anchor_->edges & WLR_EDGE_TOP) != 0 ? anchor_->bottom - box.height : box.y;
  wlr_scene_node_set_position(&tree_->node, x, y);
  if (anchor_->final_serial != 0 &&
      toplevel_->base->current.configure_serial >= anchor_->final_serial) {
    anchor_.reset();
  }
}

void XdgView::set_maximized_state(bool maximized_state) {
  if (toplevel_ != nullptr) wlr_xdg_toplevel_set_maximized(toplevel_, maximized_state);
}

// ---------------------------------------------------------------- XdgPopup
XdgPopup::XdgPopup(Server& server, wlr_xdg_popup* popup, wlr_scene_tree* parent_tree)
    : server_{server}, popup_{popup} {
  popup->base->data = wlr_scene_xdg_surface_create(parent_tree, popup->base);

  commit_.connect(popup->base->surface->events.commit, [this](void*) {
    if (popup_->base->initial_commit) {
      wlr_xdg_surface_schedule_configure(popup_->base);
    }
  });
  destroy_.connect(popup->events.destroy, [this](void*) {
    commit_.disconnect();
    destroy_.disconnect();
    popup_ = nullptr;
    server_.retire(*this);
  });
}

// ---------------------------------------------------------------- XWaylandView
XWaylandView::XWaylandView(Server& server, wlr_xwayland_surface* xsurface)
    : View{server}, xsurface_{xsurface} {
  wlr_scene_node_set_position(&tree_->node, xsurface->x, xsurface->y);

  associate_.connect(xsurface->events.associate, [this](void*) { on_associate(); });
  dissociate_.connect(xsurface->events.dissociate, [this](void*) { on_dissociate(); });
  request_configure_.connect(
      xsurface->events.request_configure, [this](wlr_xwayland_surface_configure_event* ev) {
        wlr_xwayland_surface_configure(xsurface_, ev->x, ev->y, ev->width, ev->height);
        wlr_scene_node_set_position(&tree_->node, ev->x, ev->y);
      });
  set_geometry_.connect(xsurface->events.set_geometry, [this](void*) {
    wlr_scene_node_set_position(&tree_->node, xsurface_->x, xsurface_->y);
  });
  request_activate_.connect(xsurface->events.request_activate,
                            [this](void*) { server_.focus_view(this); });
  request_move_.connect(xsurface->events.request_move,
                        [this](void*) { server_.request_x11_grab(*this, 0); });
  request_resize_.connect(xsurface->events.request_resize, [this](wlr_xwayland_resize_event* ev) {
    server_.request_x11_grab(*this, ev->edges);
  });
  request_maximize_.connect(xsurface->events.request_maximize, [this](void*) {
    server_.set_maximized(*this, xsurface_->maximized_horz && xsurface_->maximized_vert);
  });
  destroy_.connect(xsurface->events.destroy, [this](void*) {
    disconnect_all();
    xsurface_ = nullptr;
    surface_tree_ = nullptr;  // détruit avec tree_
    server_.forget_view(this);
    server_.retire(*this);
  });

  if (xsurface->surface != nullptr) {
    on_associate();
  }
}

void XWaylandView::on_associate() {
  if (xsurface_->surface == nullptr || surface_tree_ != nullptr) {
    return;
  }
  surface_tree_ = wlr_scene_subsurface_tree_create(tree_, xsurface_->surface);
  map_.connect(xsurface_->surface->events.map, [this](void*) {
    wlr_scene_node_set_position(&tree_->node, xsurface_->x, xsurface_->y);
    server_.map_view(*this);
  });
  unmap_.connect(xsurface_->surface->events.unmap, [this](void*) { server_.forget_view(this); });
}

void XWaylandView::on_dissociate() {
  map_.disconnect();
  unmap_.disconnect();
  if (surface_tree_ != nullptr) {
    wlr_scene_node_destroy(&surface_tree_->node);
    surface_tree_ = nullptr;
  }
}

void XWaylandView::disconnect_all() noexcept {
  associate_.disconnect();
  dissociate_.disconnect();
  destroy_.disconnect();
  set_geometry_.disconnect();
  request_activate_.disconnect();
  request_configure_.disconnect();
  request_move_.disconnect();
  request_resize_.disconnect();
  request_maximize_.disconnect();
  map_.disconnect();
  unmap_.disconnect();
}

void XWaylandView::set_activated(const bool activated) {
  if (xsurface_ != nullptr) {
    wlr_xwayland_surface_activate(xsurface_, activated);
  }
}

wlr_surface* XWaylandView::surface() const noexcept {
  return xsurface_ != nullptr ? xsurface_->surface : nullptr;
}

wlr_box XWaylandView::geometry() const noexcept {
  if (xsurface_ == nullptr) return {};
  return {xsurface_->x, xsurface_->y, xsurface_->width, xsurface_->height};
}

SizeLimits XWaylandView::size_limits() const noexcept {
  if (xsurface_ == nullptr || xsurface_->size_hints == nullptr) return {};
  const auto& hints = *xsurface_->size_hints;
  return {hints.min_width, hints.min_height, hints.max_width, hints.max_height};
}

void XWaylandView::move_to(int x, int y) {
  const wlr_box box = geometry();
  configure({x, y, box.width, box.height});
}

void XWaylandView::configure(const wlr_box& box) {
  if (xsurface_ == nullptr) return;
  wlr_xwayland_surface_configure(
      xsurface_, static_cast<std::int16_t>(box.x), static_cast<std::int16_t>(box.y),
      static_cast<std::uint16_t>(box.width), static_cast<std::uint16_t>(box.height));
  wlr_scene_node_set_position(&tree_->node, box.x, box.y);
}

void XWaylandView::set_maximized_state(bool maximized_state) {
  if (xsurface_ == nullptr) return;
#if OPELA_WLROOTS_API >= 19
  wlr_xwayland_surface_set_maximized(xsurface_, maximized_state, maximized_state);
#else
  wlr_xwayland_surface_set_maximized(xsurface_, maximized_state);
#endif
}

// Les fenêtres « override-redirect » (menus, tooltips X11) ne prennent pas le focus.
bool XWaylandView::wants_focus() const noexcept {
  return xsurface_ != nullptr && !xsurface_->override_redirect;
}

}  // namespace opela::compositor
