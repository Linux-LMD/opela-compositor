#pragma once

#include <array>
#include <cstdint>
#include <expected>
#include <memory>
#include <optional>
#include <set>
#include <string>
#include <vector>

#include "listener.hpp"
#include "settings.hpp"
#include "wlr.hpp"

namespace opela::compositor {

class Server;

// Base de tous les objets dont la durée de vie est liée à un objet wlroots.
// Ils sont possédés par le Server (std::unique_ptr) ; la destruction est différée
// (cf. Server::retire) pour ne jamais détruire un objet depuis son propre handler.
class Object {
 public:
  Object() = default;
  virtual ~Object() = default;
  Object(const Object&) = delete;
  Object& operator=(const Object&) = delete;
  Object(Object&&) = delete;
  Object& operator=(Object&&) = delete;
};

// Ordre = empilement (le dernier est au-dessus).
enum class SceneLayer : std::size_t { Background, Bottom, Windows, Top, Overlay, Count };

// ---------------------------------------------------------------- Output
class Output final : public Object {
 public:
  Output(Server& server, wlr_output* output);
  [[nodiscard]] wlr_output* handle() const noexcept { return output_; }
  wlr_box usable_area{};
  bool mode_forced{false};  // un mode choisi dans les paramètres est appliqué

 private:
  Server& server_;
  wlr_output* output_;
  Listener<void> frame_;
  Listener<wlr_output_event_request_state> request_state_;
  Listener<void> destroy_;
};

// ---------------------------------------------------------------- Vues (fenêtres)
// Les rectangles désignent la fenêtre, décorations comprises, dans le repère du layout.
struct SizeLimits {
  int min_width, min_height, max_width, max_height;  // max à 0 : pas de limite
};

class View : public Object {
 public:
  ~View() override;
  virtual void set_activated(bool activated) = 0;
  [[nodiscard]] virtual wlr_surface* surface() const noexcept = 0;
  [[nodiscard]] virtual bool wants_focus() const noexcept { return true; }
  [[nodiscard]] wlr_scene_tree* tree() const noexcept { return tree_; }

  [[nodiscard]] virtual wlr_box geometry() const noexcept = 0;
  [[nodiscard]] virtual SizeLimits size_limits() const noexcept = 0;
  virtual void move_to(int x, int y) = 0;
  virtual void configure(const wlr_box& box) = 0;  // position et taille
  // Redimensionnement interactif : begin_resize, des resize_to, puis end_resize.
  virtual void begin_resize(std::uint32_t /*edges*/) {}
  virtual void resize_to(const wlr_box& box) { configure(box); }
  virtual void end_resize() {}
  virtual void set_maximized_state(bool maximized) = 0;

  bool maximized{false};
  wlr_box restore_box{};  // rectangle à retrouver en quittant l'état agrandi

 protected:
  explicit View(Server& server);
  Server& server_;
  wlr_scene_tree* tree_;  // possédé par la scène ; détruit dans ~View
};

class XdgView final : public View {
 public:
  XdgView(Server& server, wlr_xdg_toplevel* toplevel);
  void set_activated(bool activated) override;
  [[nodiscard]] wlr_surface* surface() const noexcept override;
  [[nodiscard]] wlr_box geometry() const noexcept override;
  [[nodiscard]] SizeLimits size_limits() const noexcept override;
  void move_to(int x, int y) override;
  void configure(const wlr_box& box) override;
  void begin_resize(std::uint32_t edges) override;
  void resize_to(const wlr_box& box) override;
  void end_resize() override;
  void set_maximized_state(bool maximized_state) override;

 private:
  // Garde fixes les bords opposés à ceux qu'on tire, jusqu'à la dernière taille validée.
  struct Anchor {
    std::uint32_t edges;
    int right, bottom;
    std::uint32_t final_serial;  // 0 tant que le redimensionnement est en cours
  };

  void apply_anchor();
  void disconnect_all() noexcept;

  wlr_xdg_toplevel* toplevel_;
  std::optional<Anchor> anchor_;
  Listener<void> map_, unmap_, commit_, destroy_, request_maximize_, request_fullscreen_;
  Listener<wlr_xdg_toplevel_move_event> request_move_;
  Listener<wlr_xdg_toplevel_resize_event> request_resize_;
};

class XdgPopup final : public Object {
 public:
  XdgPopup(Server& server, wlr_xdg_popup* popup, wlr_scene_tree* parent_tree);

 private:
  Server& server_;
  wlr_xdg_popup* popup_;
  Listener<void> commit_, destroy_;
};

class XWaylandView final : public View {
 public:
  XWaylandView(Server& server, wlr_xwayland_surface* xsurface);
  void set_activated(bool activated) override;
  [[nodiscard]] wlr_surface* surface() const noexcept override;
  [[nodiscard]] bool wants_focus() const noexcept override;
  [[nodiscard]] wlr_box geometry() const noexcept override;
  [[nodiscard]] SizeLimits size_limits() const noexcept override;
  void move_to(int x, int y) override;
  void configure(const wlr_box& box) override;
  void set_maximized_state(bool maximized_state) override;

 private:
  void on_associate();
  void on_dissociate();
  void disconnect_all() noexcept;

  wlr_xwayland_surface* xsurface_;
  wlr_scene_tree* surface_tree_{nullptr};
  Listener<void> associate_, dissociate_, destroy_, set_geometry_, request_activate_, map_, unmap_,
      request_move_, request_maximize_;
  Listener<wlr_xwayland_surface_configure_event> request_configure_;
  Listener<wlr_xwayland_resize_event> request_resize_;
};

// ---------------------------------------------------------------- Layer shell (barre, bureau)
class LayerSurface final : public Object {
 public:
  LayerSurface(Server& server, wlr_layer_surface_v1* surface);
  ~LayerSurface() override;
  [[nodiscard]] wlr_output* output() const noexcept { return surface_ ? surface_->output : nullptr; }
  [[nodiscard]] zwlr_layer_shell_v1_layer layer() const noexcept { return surface_->current.layer; }
  [[nodiscard]] wlr_scene_layer_surface_v1* scene() const noexcept { return scene_; }
  [[nodiscard]] bool initialized() const noexcept { return surface_ && surface_->initialized; }
  [[nodiscard]] wlr_surface* surface() const noexcept {
    return surface_ ? surface_->surface : nullptr;
  }
  [[nodiscard]] zwlr_layer_surface_v1_keyboard_interactivity interactivity() const noexcept {
    return surface_ ? surface_->current.keyboard_interactive
                    : ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE;
  }

 private:
  Server& server_;
  wlr_layer_surface_v1* surface_;
  wlr_scene_layer_surface_v1* scene_;
  Listener<void> commit_, map_, unmap_, destroy_;
  Listener<wlr_xdg_popup> new_popup_;
};

// ---------------------------------------------------------------- Clavier
class Keyboard final : public Object {
 public:
  Keyboard(Server& server, wlr_keyboard* keyboard);
  void apply(const Settings& settings);  // disposition et répétition

 private:
  Server& server_;
  wlr_keyboard* keyboard_;
  Listener<void> modifiers_, destroy_;
  Listener<wlr_keyboard_key_event> key_;
};

// ---------------------------------------------------------------- Serveur
class Server {
 public:
  [[nodiscard]] static std::expected<std::unique_ptr<Server>, std::string> create();
  ~Server();
  Server(const Server&) = delete;
  Server& operator=(const Server&) = delete;
  Server(Server&&) = delete;
  Server& operator=(Server&&) = delete;

  [[nodiscard]] std::expected<void, std::string> start();
  void run();

  // --- Services pour les objets enfants
  template <typename T, typename... Args>
  T& emplace(Args&&... args) {
    auto owned = std::make_unique<T>(std::forward<Args>(args)...);
    T& ref = *owned;
    objects_.push_back(std::move(owned));
    return ref;
  }
  void retire(Object& object);

  [[nodiscard]] wlr_scene* scene() const noexcept { return scene_; }
  [[nodiscard]] wlr_scene_tree* layer_tree(SceneLayer l) const noexcept {
    return layer_trees_[static_cast<std::size_t>(l)];
  }
  [[nodiscard]] wlr_seat* seat() const noexcept { return seat_; }
  [[nodiscard]] xkb_context* xkb() const noexcept { return xkb_; }

  // --- Fenêtres
  void register_view(View* view) { views_.push_back(view); }
  void unregister_view(View* view) { std::erase(views_, view); }
  void map_view(View& view);  // place une nouvelle fenêtre puis lui donne le focus
  void focus_view(View* view);
  void forget_view(View* view);  // fenêtre masquée ou détruite
  void set_maximized(View& view, bool maximized);
  // Demandes des clients (glisser la barre de titre ou un bord).
  void request_move(View& view, std::uint32_t serial);
  void request_resize(View& view, std::uint32_t edges, std::uint32_t serial);
  void request_x11_grab(View& view, std::uint32_t edges);  // edges nul : déplacement

  // --- Clavier des surfaces layer-shell (menus, bureau)
  void focus_layer(LayerSurface& layer);
  void release_layer(LayerSurface& layer);
  void refresh_pointer();  // une surface est apparue ou a disparu sous le curseur

  void register_layer(LayerSurface* l) { layers_.push_back(l); }
  void unregister_layer(LayerSurface* l);
  void unregister_output(Output* o);
  void arrange_layers(wlr_output* output);
  void on_output_changed(wlr_output* output);
  [[nodiscard]] const Settings& settings() const noexcept { return settings_; }
  [[nodiscard]] wlr_output* first_output() const noexcept;

  // Retourne true si la combinaison est consommée par le compositeur.
  bool handle_keysym(xkb_keysym_t sym, std::uint32_t modifiers);

 private:
  Server() = default;
  [[nodiscard]] std::expected<void, std::string> init();
  void init_input();

  void on_new_output(wlr_output* output);
  void on_new_input(wlr_input_device* device);
  [[nodiscard]] View* surface_at(double lx, double ly, wlr_surface*& surface, double& sx, double& sy);
  void process_cursor_motion(std::uint32_t time_msec);
  [[nodiscard]] static std::uint32_t now_msec() noexcept;
  void on_button(const wlr_pointer_button_event& event);
  void keyboard_enter(wlr_surface* surface);
  void begin_grab(View& view, std::uint32_t edges, std::uint32_t button);
  void update_grab();
  void end_grab();
  [[nodiscard]] wlr_box usable_area_at(double lx, double ly) const;
  void keep_reachable(View& view);
  void init_settings();
  void reload_settings();
  void apply_output_settings(Output& output);
  void publish_outputs() const;  // modes disponibles, lus par l'application Paramètres
  static void collect_garbage(void* data);

  // Ordre de déclaration = ordre inverse de destruction (cf. ~Server pour le détail).
  wl_display* display_{nullptr};
  wlr_backend* backend_{nullptr};
  wlr_session* session_{nullptr};
  wlr_renderer* renderer_{nullptr};
  wlr_allocator* allocator_{nullptr};
  wlr_compositor* compositor_{nullptr};
  wlr_scene* scene_{nullptr};
  wlr_scene_output_layout* scene_layout_{nullptr};
  wlr_output_layout* layout_{nullptr};
  std::array<wlr_scene_tree*, static_cast<std::size_t>(SceneLayer::Count)> layer_trees_{};
  wlr_xdg_shell* xdg_shell_{nullptr};
  wlr_layer_shell_v1* layer_shell_{nullptr};
  wlr_xwayland* xwayland_{nullptr};
  wlr_cursor* cursor_{nullptr};
  wlr_xcursor_manager* cursor_mgr_{nullptr};
  wlr_seat* seat_{nullptr};
  xkb_context* xkb_{nullptr};

  // Déplacement (edges nul) ou redimensionnement en cours.
  struct Grab {
    View* view;
    std::uint32_t edges;
    std::uint32_t button;  // son relâchement termine l'opération
    double cursor_x, cursor_y;
    wlr_box box;
  };

  View* focused_{nullptr};
  LayerSurface* keyboard_layer_{nullptr};  // surface layer-shell qui a le clavier
  std::optional<Grab> grab_;
  std::set<std::uint32_t> swallowed_buttons_;  // appuis non transmis aux clients
  std::vector<View*> views_;                   // ordre d'empilement (le dernier est au-dessus)
  unsigned placed_views_{0};
  bool shutting_down_{false};
  Settings settings_;
  int settings_fd_{-1};
  wl_event_source* settings_source_{nullptr};
  // Position (repère du layout) de la surface qui a le pointeur ; sert pendant un grab implicite.
  double surface_origin_x_{0};
  double surface_origin_y_{0};
  std::vector<LayerSurface*> layers_;
  std::vector<Output*> outputs_;
  std::vector<std::unique_ptr<Object>> objects_;
  std::vector<std::unique_ptr<Object>> graveyard_;
  bool gc_scheduled_{false};

  Listener<wlr_output> new_output_;
  Listener<wlr_input_device> new_input_;
  Listener<wlr_xdg_toplevel> new_toplevel_;
  Listener<wlr_xdg_popup> new_popup_;
  Listener<wlr_layer_surface_v1> new_layer_surface_;
  Listener<wlr_xwayland_surface> new_xwayland_surface_;
  Listener<void> cursor_frame_;
  Listener<wlr_pointer_motion_event> cursor_motion_;
  Listener<wlr_pointer_motion_absolute_event> cursor_motion_abs_;
  Listener<wlr_pointer_button_event> cursor_button_;
  Listener<wlr_pointer_axis_event> cursor_axis_;
  Listener<wlr_seat_pointer_request_set_cursor_event> request_cursor_;
  Listener<wlr_seat_request_set_selection_event> request_selection_;
};

}  // namespace opela::compositor
