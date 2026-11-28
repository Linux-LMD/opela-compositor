// Seat, curseur, clavier.
#include <cstdint>
#include <span>

#include "server.hpp"

namespace opela::compositor {

// ---------------------------------------------------------------- Keyboard
Keyboard::Keyboard(Server& server, wlr_keyboard* keyboard) : server_{server}, keyboard_{keyboard} {
  apply(server.settings());
  wlr_seat_set_keyboard(server.seat(), keyboard);

  modifiers_.connect(keyboard->events.modifiers, [this](void*) {
    wlr_seat_set_keyboard(server_.seat(), keyboard_);
    wlr_seat_keyboard_notify_modifiers(server_.seat(), &keyboard_->modifiers);
  });

  key_.connect(keyboard->events.key, [this](wlr_keyboard_key_event* ev) {
    const std::uint32_t keycode = ev->keycode + 8;  // libinput -> xkb
    const xkb_keysym_t* syms = nullptr;
    const int count = xkb_state_key_get_syms(keyboard_->xkb_state, keycode, &syms);

    bool handled = false;
    if (ev->state == WL_KEYBOARD_KEY_STATE_PRESSED && count > 0 && syms != nullptr) {
      const std::uint32_t mods = wlr_keyboard_get_modifiers(keyboard_);
      for (const xkb_keysym_t sym : std::span{syms, static_cast<std::size_t>(count)}) {
        handled = server_.handle_keysym(sym, mods) || handled;
      }
    }
    if (!handled) {
      wlr_seat_set_keyboard(server_.seat(), keyboard_);
      wlr_seat_keyboard_notify_key(server_.seat(), ev->time_msec, ev->keycode, ev->state);
    }
  });

  destroy_.connect(keyboard->base.events.destroy, [this](void*) {
    modifiers_.disconnect();
    key_.disconnect();
    destroy_.disconnect();
    server_.retire(*this);
  });
}

void Keyboard::apply(const Settings& settings) {
  xkb_rule_names names{};
  names.layout = settings.keyboard_layout.c_str();
  xkb_keymap* keymap = xkb_keymap_new_from_names(
      server_.xkb(), settings.keyboard_layout.empty() ? nullptr : &names,
      XKB_KEYMAP_COMPILE_NO_FLAGS);
  if (keymap != nullptr) {
    wlr_keyboard_set_keymap(keyboard_, keymap);
    xkb_keymap_unref(keymap);
  } else {
    wlr_log(WLR_ERROR, "disposition clavier inconnue : %s", settings.keyboard_layout.c_str());
  }
  wlr_keyboard_set_repeat_info(keyboard_, settings.repeat_rate, settings.repeat_delay);
}

bool Server::handle_keysym(xkb_keysym_t sym, std::uint32_t modifiers) {
  // Changement de VT (Ctrl+Alt+F1..F12), uniquement sur une vraie session.
  if (sym >= XKB_KEY_XF86Switch_VT_1 && sym <= XKB_KEY_XF86Switch_VT_12) {
    if (session_ != nullptr) {
      wlr_session_change_vt(session_, sym - XKB_KEY_XF86Switch_VT_1 + 1);
    }
    return true;
  }
  if ((modifiers & WLR_MODIFIER_ALT) != 0 && sym == XKB_KEY_Escape) {
    wl_display_terminate(display_);
    return true;
  }
  return false;
}

// ---------------------------------------------------------------- Server : entrées
void Server::init_input() {
  xkb_ = xkb_context_new(XKB_CONTEXT_NO_FLAGS);

  cursor_ = wlr_cursor_create();
  wlr_cursor_attach_output_layout(cursor_, layout_);
  cursor_mgr_ = wlr_xcursor_manager_create(nullptr, 24);

  seat_ = wlr_seat_create(display_, "seat0");

  new_input_.connect(backend_->events.new_input, [this](wlr_input_device* d) { on_new_input(d); });

  cursor_motion_.connect(cursor_->events.motion, [this](wlr_pointer_motion_event* ev) {
    wlr_cursor_move(cursor_, &ev->pointer->base, ev->delta_x, ev->delta_y);
    process_cursor_motion(ev->time_msec);
  });
  cursor_motion_abs_.connect(cursor_->events.motion_absolute,
                             [this](wlr_pointer_motion_absolute_event* ev) {
                               wlr_cursor_warp_absolute(cursor_, &ev->pointer->base, ev->x, ev->y);
                               process_cursor_motion(ev->time_msec);
                             });
  cursor_button_.connect(cursor_->events.button,
                         [this](wlr_pointer_button_event* ev) { on_button(*ev); });
  cursor_axis_.connect(cursor_->events.axis, [this](wlr_pointer_axis_event* ev) {
    wlr_seat_pointer_notify_axis(seat_, ev->time_msec, ev->orientation, ev->delta,
                                 ev->delta_discrete, ev->source, ev->relative_direction);
  });
  cursor_frame_.connect(cursor_->events.frame, [this](void*) { wlr_seat_pointer_notify_frame(seat_); });

  request_cursor_.connect(seat_->events.request_set_cursor,
                          [this](wlr_seat_pointer_request_set_cursor_event* ev) {
                            if (seat_->pointer_state.focused_client == ev->seat_client) {
                              wlr_cursor_set_surface(cursor_, ev->surface, ev->hotspot_x, ev->hotspot_y);
                            }
                          });
  request_selection_.connect(seat_->events.request_set_selection,
                             [this](wlr_seat_request_set_selection_event* ev) {
                               wlr_seat_set_selection(seat_, ev->source, ev->serial);
                             });
}

void Server::on_new_input(wlr_input_device* device) {
  switch (device->type) {
    case WLR_INPUT_DEVICE_KEYBOARD:
      emplace<Keyboard>(*this, wlr_keyboard_from_input_device(device));
      break;
    case WLR_INPUT_DEVICE_POINTER:
      wlr_cursor_attach_input_device(cursor_, device);
      break;
    default:
      break;
  }
  wlr_seat_set_capabilities(seat_, WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD);
}

void Server::on_button(const wlr_pointer_button_event& event) {
  if (event.state != WL_POINTER_BUTTON_STATE_PRESSED) {
    if (swallowed_buttons_.erase(event.button) == 0) {
      wlr_seat_pointer_notify_button(seat_, event.time_msec, event.button, event.state);
    }
    if (grab_ && grab_->button == event.button) {
      end_grab();
    } else if (!grab_ && seat_->pointer_state.button_count == 0) {
      // Dernier bouton relâché : le focus revient à la surface sous le curseur.
      process_cursor_motion(event.time_msec);
    }
    return;
  }
  if (grab_) {
    swallowed_buttons_.insert(event.button);
    return;
  }

  wlr_surface* surface = nullptr;
  double sx = 0, sy = 0;
  View* view = surface_at(cursor_->x, cursor_->y, surface, sx, sy);

  // Alt + glisser : bouton gauche pour déplacer, droit pour redimensionner (coin le plus proche).
  wlr_keyboard* kb = wlr_seat_get_keyboard(seat_);
  const bool alt = kb != nullptr && (wlr_keyboard_get_modifiers(kb) & WLR_MODIFIER_ALT) != 0;
  if (alt && view != nullptr && view->wants_focus() &&
      (event.button == BTN_LEFT || event.button == BTN_RIGHT)) {
    swallowed_buttons_.insert(event.button);
    focus_view(view);
    std::uint32_t edges = 0;
    if (event.button == BTN_RIGHT) {
      const wlr_box box = view->geometry();
      edges |= cursor_->x < box.x + box.width / 2.0 ? WLR_EDGE_LEFT : WLR_EDGE_RIGHT;
      edges |= cursor_->y < box.y + box.height / 2.0 ? WLR_EDGE_TOP : WLR_EDGE_BOTTOM;
    }
    begin_grab(*view, edges, event.button);
    return;
  }

  // Le focus clavier précède le clic, pour que le client connaisse les modificateurs (Ctrl+clic).
  if (view != nullptr) {
    focus_view(view);
  } else if (surface != nullptr) {
    wlr_surface* root = wlr_surface_get_root_surface(surface);
    if (auto* layer = wlr_layer_surface_v1_try_from_wlr_surface(root);
        layer != nullptr && layer->data != nullptr &&
        layer->current.keyboard_interactive != ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE) {
      focus_layer(*static_cast<LayerSurface*>(layer->data));
    }
  }
  wlr_seat_pointer_notify_button(seat_, event.time_msec, event.button, event.state);
}

std::uint32_t Server::now_msec() noexcept {
  timespec now{};
  clock_gettime(CLOCK_MONOTONIC, &now);  // même horloge que les événements d'entrée
  return static_cast<std::uint32_t>(now.tv_sec * 1000 + now.tv_nsec / 1000000);
}

void Server::refresh_pointer() {
  if (!shutting_down_ && !grab_) process_cursor_motion(now_msec());
}

View* Server::surface_at(double lx, double ly, wlr_surface*& surface, double& sx, double& sy) {
  surface = nullptr;
  wlr_scene_node* node = wlr_scene_node_at(&scene_->tree.node, lx, ly, &sx, &sy);
  if (node == nullptr || node->type != WLR_SCENE_NODE_BUFFER) return nullptr;

  wlr_scene_surface* scene_surface =
      wlr_scene_surface_try_from_buffer(wlr_scene_buffer_from_node(node));
  if (scene_surface == nullptr) return nullptr;
  surface = scene_surface->surface;

  // Remonter l'arbre jusqu'à la vue propriétaire (node.data est toujours un Object*).
  for (wlr_scene_tree* tree = node->parent; tree != nullptr; tree = tree->node.parent) {
    if (tree->node.data != nullptr) {
      return dynamic_cast<View*>(static_cast<Object*>(tree->node.data));
    }
  }
  return nullptr;
}

void Server::process_cursor_motion(std::uint32_t time_msec) {
  if (grab_) {
    update_grab();
    return;
  }

  // Grab implicite : tant qu'un bouton est enfoncé, la surface où le glisser a commencé
  // garde le pointeur, même s'il en sort (sélection sur le bureau passant sur la barre).
  const wlr_seat_pointer_state& pointer = seat_->pointer_state;
  if (pointer.button_count > 0 && pointer.focused_surface != nullptr && seat_->drag == nullptr) {
    wlr_seat_pointer_notify_motion(seat_, time_msec, cursor_->x - surface_origin_x_,
                                   cursor_->y - surface_origin_y_);
    return;
  }

  wlr_surface* surface = nullptr;
  double sx = 0, sy = 0;
  (void)surface_at(cursor_->x, cursor_->y, surface, sx, sy);  // seule la surface nous intéresse

  if (surface == nullptr) {
    wlr_cursor_set_xcursor(cursor_, cursor_mgr_, "default");
    wlr_seat_pointer_clear_focus(seat_);
    return;
  }
  surface_origin_x_ = cursor_->x - sx;
  surface_origin_y_ = cursor_->y - sy;
  wlr_seat_pointer_notify_enter(seat_, surface, sx, sy);
  wlr_seat_pointer_notify_motion(seat_, time_msec, sx, sy);
}

}  // namespace opela::compositor
