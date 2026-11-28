// Placement, déplacement, redimensionnement et agrandissement des fenêtres.
#include <algorithm>
#include <climits>
#include <cmath>

#include "server.hpp"

namespace opela::compositor {

namespace {
constexpr int kMinWidth = 120;
constexpr int kMinHeight = 80;
constexpr int kReachable = 64;       // largeur qui doit rester visible à l'horizontale
constexpr int kTitleHeight = 32;     // hauteur qui doit rester au-dessus de la barre
constexpr int kCascadeStart = 48;
constexpr int kCascadeStep = 32;
constexpr unsigned kCascadeLength = 8;

// std::clamp exige min <= max : ici le minimum l'emporte.
int bounded(int value, int low, int high) { return std::max(low, std::min(value, high)); }
}  // namespace

wlr_box Server::usable_area_at(double lx, double ly) const {
  wlr_output* output = wlr_output_layout_output_at(layout_, lx, ly);
  if (output == nullptr) output = first_output();
  auto it = std::ranges::find(outputs_, output, &Output::handle);
  return it != outputs_.end() ? (*it)->usable_area : wlr_box{0, 0, 1280, 720};
}

void Server::map_view(View& view) {
  if (view.wants_focus()) {  // les menus X11 gardent la position demandée
    if (view.maximized) {
      view.configure(usable_area_at(cursor_->x, cursor_->y));
    } else {
      // En cascade, pour que les fenêtres successives ne se recouvrent pas exactement.
      const wlr_box area = usable_area_at(cursor_->x, cursor_->y);
      const wlr_box box = view.geometry();
      const int offset =
          kCascadeStart + static_cast<int>(placed_views_++ % kCascadeLength) * kCascadeStep;
      // Une fenêtre plus grande que l'écran (échelle élevée) est réduite à la zone libre.
      const SizeLimits limits = view.size_limits();
      const int width = std::max(std::min(box.width, area.width), limits.min_width);
      const int height = std::max(std::min(box.height, area.height), limits.min_height);
      const int x = bounded(area.x + offset, area.x, area.x + area.width - width);
      const int y = bounded(area.y + offset, area.y, area.y + area.height - height);
      if (width != box.width || height != box.height) {
        view.configure({x, y, width, height});
      } else {
        view.move_to(x, y);
      }
    }
  }
  focus_view(&view);
  refresh_pointer();
}

void Server::keep_reachable(View& view) {
  const wlr_box box = view.geometry();
  const wlr_box area = usable_area_at(box.x + box.width / 2.0, box.y);
  const int x = bounded(box.x, area.x + kReachable - box.width, area.x + area.width - kReachable);
  const int y = bounded(box.y, area.y, area.y + area.height - kTitleHeight);
  if (x != box.x || y != box.y) view.move_to(x, y);
}

void Server::set_maximized(View& view, bool maximized) {
  if (view.maximized == maximized) return;
  if (grab_ && grab_->view == &view) end_grab();
  view.maximized = maximized;
  view.set_maximized_state(maximized);
  if (maximized) {
    view.restore_box = view.geometry();
    view.configure(usable_area_at(view.restore_box.x + view.restore_box.width / 2.0,
                                  view.restore_box.y + view.restore_box.height / 2.0));
  } else {
    view.configure(view.restore_box);
  }
}

void Server::request_move(View& view, std::uint32_t serial) {
  // Refuser les demandes qui ne viennent pas d'un clic en cours sur cette fenêtre.
  wlr_surface* focused = seat_->pointer_state.focused_surface;
  if (focused == nullptr || wlr_surface_get_root_surface(focused) != view.surface() ||
      !wlr_seat_validate_pointer_grab_serial(seat_, nullptr, serial)) {
    return;
  }
  begin_grab(view, 0, seat_->pointer_state.grab_button);
}

void Server::request_resize(View& view, std::uint32_t edges, std::uint32_t serial) {
  wlr_surface* focused = seat_->pointer_state.focused_surface;
  if (edges == 0 || focused == nullptr ||
      wlr_surface_get_root_surface(focused) != view.surface() ||
      !wlr_seat_validate_pointer_grab_serial(seat_, nullptr, serial)) {
    return;
  }
  begin_grab(view, edges, seat_->pointer_state.grab_button);
}

void Server::request_x11_grab(View& view, std::uint32_t edges) {
  // X11 n'a pas de numéro de série : exiger un bouton enfoncé sur la fenêtre.
  wlr_surface* focused = seat_->pointer_state.focused_surface;
  if (seat_->pointer_state.button_count == 0 || focused == nullptr ||
      wlr_surface_get_root_surface(focused) != view.surface()) {
    return;
  }
  begin_grab(view, edges, seat_->pointer_state.grab_button);
}

void Server::begin_grab(View& view, std::uint32_t edges, std::uint32_t button) {
  if (grab_ || !view.wants_focus()) return;
  if (view.maximized) {
    // Redimensionner part de la taille agrandie ; déplacer restaure la taille sous le curseur.
    const wlr_box large = view.geometry();
    view.maximized = false;
    view.set_maximized_state(false);
    if (edges == 0 && large.width > 0) {
      wlr_box box = view.restore_box;
      const double ratio = (cursor_->x - large.x) / large.width;
      box.x = static_cast<int>(std::lround(cursor_->x - ratio * box.width));
      box.y = large.y;
      view.configure(box);
      grab_ = Grab{&view, edges, button, cursor_->x, cursor_->y, box};
    }
  }
  if (!grab_) grab_ = Grab{&view, edges, button, cursor_->x, cursor_->y, view.geometry()};

  if (edges != 0) view.begin_resize(edges);
  wlr_seat_pointer_clear_focus(seat_);
  wlr_cursor_set_xcursor(cursor_, cursor_mgr_,
                         edges == 0 ? "grabbing"
                                    : wlr_xcursor_get_resize_name(static_cast<wlr_edges>(edges)));
}

void Server::update_grab() {
  const Grab& grab = *grab_;
  const int dx = static_cast<int>(std::lround(cursor_->x - grab.cursor_x));
  const int dy = static_cast<int>(std::lround(cursor_->y - grab.cursor_y));

  if (grab.edges == 0) {
    const wlr_box area = usable_area_at(cursor_->x, cursor_->y);
    grab.view->move_to(bounded(grab.box.x + dx, area.x + kReachable - grab.box.width,
                               area.x + area.width - kReachable),
                       bounded(grab.box.y + dy, area.y, area.y + area.height - kTitleHeight));
    return;
  }

  const SizeLimits limits = grab.view->size_limits();
  const int min_width = std::max(limits.min_width, kMinWidth);
  const int min_height = std::max(limits.min_height, kMinHeight);
  const int max_width = limits.max_width > 0 ? limits.max_width : INT_MAX;
  const int max_height = limits.max_height > 0 ? limits.max_height : INT_MAX;

  wlr_box box = grab.box;
  if ((grab.edges & WLR_EDGE_LEFT) != 0) {
    box.width = bounded(grab.box.width - dx, min_width, max_width);
    box.x = grab.box.x + grab.box.width - box.width;
  } else if ((grab.edges & WLR_EDGE_RIGHT) != 0) {
    box.width = bounded(grab.box.width + dx, min_width, max_width);
  }
  if ((grab.edges & WLR_EDGE_TOP) != 0) {
    box.height = bounded(grab.box.height - dy, min_height, max_height);
    box.y = grab.box.y + grab.box.height - box.height;
  } else if ((grab.edges & WLR_EDGE_BOTTOM) != 0) {
    box.height = bounded(grab.box.height + dy, min_height, max_height);
  }
  grab.view->resize_to(box);
}

void Server::end_grab() {
  if (!grab_) return;
  const Grab grab = *grab_;
  grab_.reset();
  if (grab.edges != 0) grab.view->end_resize();
  process_cursor_motion(now_msec());
}

}  // namespace opela::compositor
