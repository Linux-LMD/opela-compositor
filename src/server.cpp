#include "server.hpp"

#include <sys/inotify.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <cstddef>
#include <csignal>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <ranges>

namespace opela::compositor {

std::expected<std::unique_ptr<Server>, std::string> Server::create() {
  std::unique_ptr<Server> server{new Server()};
  if (auto result = server->init(); !result) {
    return std::unexpected(std::move(result).error());
  }
  return server;
}

std::expected<void, std::string> Server::init() {
  display_ = wl_display_create();
  if (display_ == nullptr) return std::unexpected("wl_display_create a échoué");
  wl_event_loop* loop = wl_display_get_event_loop(display_);

  backend_ = wlr_backend_autocreate(loop, &session_);
  if (backend_ == nullptr) return std::unexpected("impossible de créer le backend wlroots");

  renderer_ = wlr_renderer_autocreate(backend_);
  if (renderer_ == nullptr) return std::unexpected("impossible de créer le renderer");
  if (!wlr_renderer_init_wl_display(renderer_, display_)) {
    return std::unexpected("wlr_renderer_init_wl_display a échoué");
  }

  allocator_ = wlr_allocator_autocreate(backend_, renderer_);
  if (allocator_ == nullptr) return std::unexpected("impossible de créer l'allocator");

  compositor_ = wlr_compositor_create(display_, 6, renderer_);
  wlr_subcompositor_create(display_);
  wlr_data_device_manager_create(display_);

  layout_ = wlr_output_layout_create(display_);
  scene_ = wlr_scene_create();
  if (compositor_ == nullptr || layout_ == nullptr || scene_ == nullptr) {
    return std::unexpected("initialisation du compositeur/de la scène incomplète");
  }
  scene_layout_ = wlr_scene_attach_output_layout(scene_, layout_);
  for (auto& tree : layer_trees_) tree = wlr_scene_tree_create(&scene_->tree);
  wlr_xdg_output_manager_v1_create(display_, layout_);

  xdg_shell_ = wlr_xdg_shell_create(display_, 3);
  layer_shell_ = wlr_layer_shell_v1_create(display_, 4);
  if (xdg_shell_ == nullptr || layer_shell_ == nullptr) {
    return std::unexpected("impossible de créer xdg-shell / layer-shell");
  }

  new_output_.connect(backend_->events.new_output, [this](wlr_output* o) { on_new_output(o); });

  new_toplevel_.connect(xdg_shell_->events.new_toplevel,
                        [this](wlr_xdg_toplevel* t) { emplace<XdgView>(*this, t); });
  new_popup_.connect(xdg_shell_->events.new_popup, [this](wlr_xdg_popup* popup) {
    // Un popup xdg dont le parent est une fenêtre xdg : on se rattache à son arbre de scène.
    if (popup->parent == nullptr) return;
    wlr_xdg_surface* parent = wlr_xdg_surface_try_from_wlr_surface(popup->parent);
    if (parent == nullptr || parent->data == nullptr) return;
    emplace<XdgPopup>(*this, popup, static_cast<wlr_scene_tree*>(parent->data));
  });
  new_layer_surface_.connect(layer_shell_->events.new_surface, [this](wlr_layer_surface_v1* s) {
    if (s->output == nullptr) s->output = first_output();
    if (s->output == nullptr) {
      wlr_layer_surface_v1_destroy(s);  // aucune sortie disponible
      return;
    }
    emplace<LayerSurface>(*this, s);
  });

  // XWayland : optionnel (le binaire Xwayland peut être absent).
  xwayland_ = wlr_xwayland_create(display_, compositor_, false);
  if (xwayland_ != nullptr) {
    new_xwayland_surface_.connect(xwayland_->events.new_surface,
                                  [this](wlr_xwayland_surface* s) { emplace<XWaylandView>(*this, s); });
  } else {
    wlr_log(WLR_ERROR, "XWayland indisponible : les applications X11 ne démarreront pas");
  }

  init_input();
  init_settings();
  return {};
}

std::expected<void, std::string> Server::start() {
  const char* socket = wl_display_add_socket_auto(display_);
  if (socket == nullptr) return std::unexpected("impossible de créer le socket Wayland");

  wl_event_loop* loop = wl_display_get_event_loop(display_);
  auto quit = [](int, void* data) -> int {
    wl_display_terminate(static_cast<wl_display*>(data));
    return 0;
  };
  wl_event_loop_add_signal(loop, SIGINT, quit, display_);
  wl_event_loop_add_signal(loop, SIGTERM, quit, display_);

  if (!wlr_backend_start(backend_)) return std::unexpected("wlr_backend_start a échoué");

  setenv("WAYLAND_DISPLAY", socket, 1);
  if (xwayland_ != nullptr) {
    wlr_xwayland_set_seat(xwayland_, seat_);
    setenv("DISPLAY", xwayland_->display_name, 1);
  }
  wlr_log(WLR_INFO, "Opela tourne sur WAYLAND_DISPLAY=%s", socket);
  return {};
}

void Server::run() { wl_display_run(display_); }

Server::~Server() {
  shutting_down_ = true;
  if (settings_source_ != nullptr) wl_event_source_remove(settings_source_);
  if (settings_fd_ >= 0) close(settings_fd_);
  // 1. Détruire les objets enfants (leurs listeners se retirent des signaux).
  objects_.clear();
  graveyard_.clear();
  // 2. Retirer les listeners du serveur avant de détruire les objets wlroots.
  new_output_.disconnect();
  new_input_.disconnect();
  new_toplevel_.disconnect();
  new_popup_.disconnect();
  new_layer_surface_.disconnect();
  new_xwayland_surface_.disconnect();
  cursor_frame_.disconnect();
  cursor_motion_.disconnect();
  cursor_motion_abs_.disconnect();
  cursor_button_.disconnect();
  cursor_axis_.disconnect();
  request_cursor_.disconnect();
  request_selection_.disconnect();
  // 3. Xwayland d'abord : sinon wlroots le relance pendant la destruction des clients.
  if (xwayland_ != nullptr) {
    wlr_xwayland_destroy(xwayland_);
    xwayland_ = nullptr;
  }
  // 4. Ordre de démontage imposé par wlroots (cf. tinywl).
  if (display_ != nullptr) wl_display_destroy_clients(display_);
  if (scene_ != nullptr) wlr_scene_node_destroy(&scene_->tree.node);
  if (cursor_mgr_ != nullptr) wlr_xcursor_manager_destroy(cursor_mgr_);
  if (cursor_ != nullptr) wlr_cursor_destroy(cursor_);
  if (allocator_ != nullptr) wlr_allocator_destroy(allocator_);
  if (renderer_ != nullptr) wlr_renderer_destroy(renderer_);
  if (backend_ != nullptr) wlr_backend_destroy(backend_);
  if (xkb_ != nullptr) xkb_context_unref(xkb_);
  if (display_ != nullptr) wl_display_destroy(display_);
}

// ---- Cycle de vie différé -------------------------------------------------

void Server::retire(Object& object) {
  auto it = std::ranges::find_if(objects_, [&](const auto& p) { return p.get() == &object; });
  if (it == objects_.end()) return;
  graveyard_.push_back(std::move(*it));
  objects_.erase(it);
  if (!gc_scheduled_) {
    gc_scheduled_ = true;
    wl_event_loop_add_idle(wl_display_get_event_loop(display_), &Server::collect_garbage, this);
  }
}

void Server::collect_garbage(void* data) {
  auto* self = static_cast<Server*>(data);
  self->graveyard_.clear();
  self->gc_scheduled_ = false;
}

// ---- Sorties / couches ----------------------------------------------------

void Server::on_new_output(wlr_output* output) {
  if (!wlr_output_init_render(output, allocator_, renderer_)) return;

  wlr_output_state state;
  wlr_output_state_init(&state);
  wlr_output_state_set_enabled(&state, true);
  if (wlr_output_mode* mode = wlr_output_preferred_mode(output); mode != nullptr) {
    wlr_output_state_set_mode(&state, mode);
  }
  const bool committed = wlr_output_commit_state(output, &state);
  wlr_output_state_finish(&state);
  if (!committed) return;

  Output& obj = emplace<Output>(*this, output);
  outputs_.push_back(&obj);

  wlr_output_layout_output* l_output = wlr_output_layout_add_auto(layout_, output);
  wlr_scene_output* s_output = wlr_scene_output_create(scene_, output);
  wlr_scene_output_layout_add_output(scene_layout_, l_output, s_output);

  apply_output_settings(obj);
  on_output_changed(output);
}

wlr_output* Server::first_output() const noexcept {
  return outputs_.empty() ? nullptr : outputs_.front()->handle();
}

void Server::unregister_output(Output* o) { std::erase(outputs_, o); }
void Server::unregister_layer(LayerSurface* l) { std::erase(layers_, l); }

void Server::arrange_layers(wlr_output* output) {
  auto it = std::ranges::find(outputs_, output, &Output::handle);
  if (it == outputs_.end()) return;

  wlr_box full{};
  wlr_output_layout_get_box(layout_, output, &full);
  wlr_box usable = full;

  // Du dessus vers le dessous : les zones exclusives des couches hautes sont prioritaires.
  for (auto level : {ZWLR_LAYER_SHELL_V1_LAYER_OVERLAY, ZWLR_LAYER_SHELL_V1_LAYER_TOP,
                     ZWLR_LAYER_SHELL_V1_LAYER_BOTTOM, ZWLR_LAYER_SHELL_V1_LAYER_BACKGROUND}) {
    for (LayerSurface* ls : layers_) {
      // Avant son premier commit, une surface ne peut pas encore être configurée.
      if (ls->initialized() && ls->output() == output && ls->layer() == level) {
        wlr_scene_layer_surface_v1_configure(ls->scene(), &full, &usable);
      }
    }
  }
  if (wlr_box_equal(&(*it)->usable_area, &usable)) return;
  (*it)->usable_area = usable;

  // Les fenêtres agrandies suivent la zone libre, par exemple quand la barre change de taille.
  for (View* view : views_) {
    if (view->maximized && view->surface() != nullptr && view->surface()->mapped) {
      const wlr_box box = view->geometry();
      view->configure(usable_area_at(box.x, box.y));
    }
  }
}

void Server::on_output_changed(wlr_output* output) {
  arrange_layers(output);
  for (View* view : views_) {
    if (view->surface() == nullptr || !view->surface()->mapped || !view->wants_focus()) continue;
    if (view->maximized) {
      const wlr_box box = view->geometry();
      view->configure(usable_area_at(box.x, box.y));
    } else {
      keep_reachable(*view);
    }
  }
  publish_outputs();
}

// ---- Réglages -------------------------------------------------------------

void Server::init_settings() {
  const auto directory = settings_directory();
  settings_ = load_settings(directory / "desktop.ini");

  std::error_code error;
  std::filesystem::create_directories(directory, error);
  settings_fd_ = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
  if (settings_fd_ < 0 || inotify_add_watch(settings_fd_, directory.c_str(),
                                            // IN_CREATE : Qt lie directement un nouveau fichier.
                                            IN_CREATE | IN_CLOSE_WRITE | IN_MOVED_TO | IN_DELETE) < 0) {
    wlr_log(WLR_ERROR, "réglages non surveillés : %s", directory.c_str());
    return;
  }
  settings_source_ = wl_event_loop_add_fd(
      wl_display_get_event_loop(display_), settings_fd_, WL_EVENT_READABLE,
      [](int fd, std::uint32_t, void* data) -> int {
        alignas(inotify_event) std::array<char, 4096> buffer{};
        bool changed = false;
        for (ssize_t length = 0; (length = read(fd, buffer.data(), buffer.size())) > 0;) {
          for (std::size_t offset = 0; offset < static_cast<std::size_t>(length);) {
            inotify_event event{};
            std::memcpy(&event, buffer.data() + offset, sizeof(event));
            const char* name = buffer.data() + offset + sizeof(event);
            changed = changed || (event.len > 0 && std::strcmp(name, "desktop.ini") == 0);
            offset += sizeof(event) + event.len;
          }
        }
        if (changed) static_cast<Server*>(data)->reload_settings();
        return 0;
      },
      this);
}

void Server::reload_settings() {
  settings_ = load_settings(settings_directory() / "desktop.ini");
  for (const auto& object : objects_) {
    if (auto* keyboard = dynamic_cast<Keyboard*>(object.get())) keyboard->apply(settings_);
  }
  for (Output* output : outputs_) {
    apply_output_settings(*output);
    on_output_changed(output->handle());
  }
}

void Server::apply_output_settings(Output& output) {
  wlr_output* handle = output.handle();
  wlr_output_mode* wanted = nullptr;
  // Parcours de la liste des modes sans la macro wl_list_for_each (conversions C).
  for (wl_list* link = handle->modes.next; link != &handle->modes; link = link->next) {
    auto* mode = reinterpret_cast<wlr_output_mode*>(reinterpret_cast<char*>(link) -
                                                    offsetof(wlr_output_mode, link));
    if (mode->width == settings_.mode_width && mode->height == settings_.mode_height &&
        mode->refresh == settings_.mode_refresh) {
      wanted = mode;
    }
  }
  const bool forced = wanted != nullptr;
  if (!forced && output.mode_forced) wanted = wlr_output_preferred_mode(handle);

  wlr_output_state state;
  wlr_output_state_init(&state);
  if (wanted != nullptr && wanted != handle->current_mode) wlr_output_state_set_mode(&state, wanted);
  const auto scale = static_cast<float>(settings_.scale);
  if (scale != handle->scale) wlr_output_state_set_scale(&state, scale);
  if (state.committed != 0 && !wlr_output_commit_state(handle, &state)) {
    wlr_log(WLR_ERROR, "réglages d'affichage refusés par la sortie %s", handle->name);
  } else {
    output.mode_forced = forced;
  }
  wlr_output_state_finish(&state);
}

void Server::publish_outputs() const {
  const char* runtime = std::getenv("XDG_RUNTIME_DIR");
  wlr_output* output = first_output();
  if (runtime == nullptr || output == nullptr) return;

  const auto directory = std::filesystem::path{runtime} / "opela";
  std::error_code error;
  std::filesystem::create_directories(directory, error);
  const auto target = directory / "outputs.ini";
  const auto temporary = directory / "outputs.ini.tmp";
  {
    std::ofstream file{temporary, std::ios::trunc};
    file << "[output]\nname=" << output->name << "\nwidth=" << output->width
         << "\nheight=" << output->height << "\nmodes=";
    const char* separator = "";
    for (wl_list* link = output->modes.next; link != &output->modes; link = link->next) {
      const auto* mode = reinterpret_cast<const wlr_output_mode*>(
          reinterpret_cast<const char*>(link) - offsetof(wlr_output_mode, link));
      file << separator << mode->width << 'x' << mode->height << '@' << mode->refresh;
      separator = ",";
    }
    file << '\n';
  }
  std::filesystem::rename(temporary, target, error);  // remplacement atomique
  if (error) wlr_log(WLR_ERROR, "écriture impossible : %s", target.c_str());
}

// ---- Focus ----------------------------------------------------------------

void Server::keyboard_enter(wlr_surface* surface) {
  if (wlr_keyboard* kb = wlr_seat_get_keyboard(seat_); kb != nullptr) {
    wlr_seat_keyboard_notify_enter(seat_, surface, kb->keycodes, kb->num_keycodes, &kb->modifiers);
  } else {
    wlr_seat_keyboard_notify_enter(seat_, surface, nullptr, 0, nullptr);
  }
}

void Server::focus_view(View* view) {
  if (view == nullptr || !view->wants_focus()) return;
  wlr_surface* surface = view->surface();
  if (surface == nullptr) return;

  if (focused_ != nullptr && focused_ != view) focused_->set_activated(false);
  focused_ = view;
  wlr_scene_node_raise_to_top(&view->tree()->node);
  std::erase(views_, view);
  views_.push_back(view);
  view->set_activated(true);

  // Un menu ouvert garde le clavier jusqu'à sa fermeture.
  if (keyboard_layer_ != nullptr &&
      keyboard_layer_->interactivity() == ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_EXCLUSIVE) {
    return;
  }
  keyboard_layer_ = nullptr;
  keyboard_enter(surface);
}

void Server::forget_view(View* view) {
  if (grab_ && grab_->view == view) grab_.reset();
  if (focused_ != view) return;
  focused_ = nullptr;
  if (shutting_down_ || seat_ == nullptr) return;
  if (keyboard_layer_ == nullptr) wlr_seat_keyboard_notify_clear_focus(seat_);
  // Le focus passe à la fenêtre visible la plus haute.
  for (View* candidate : views_ | std::views::reverse) {
    if (candidate == view || !candidate->wants_focus()) continue;
    if (wlr_surface* surface = candidate->surface(); surface != nullptr && surface->mapped) {
      focus_view(candidate);
      break;
    }
  }
}

void Server::focus_layer(LayerSurface& layer) {
  wlr_surface* surface = layer.surface();
  if (surface == nullptr) return;
  if (focused_ != nullptr) focused_->set_activated(false);
  keyboard_layer_ = &layer;
  keyboard_enter(surface);
}

void Server::release_layer(LayerSurface& layer) {
  if (keyboard_layer_ != &layer) return;
  keyboard_layer_ = nullptr;
  if (shutting_down_ || seat_ == nullptr) return;
  if (focused_ != nullptr) {
    focus_view(focused_);
  } else {
    wlr_seat_keyboard_notify_clear_focus(seat_);
  }
}

}  // namespace opela::compositor
