// Enveloppe RAII d'un wl_listener.
// Le listener est retiré automatiquement du signal à la destruction, ce qui évite
// les use-after-free classiques de wl_signal_add / wl_list_remove manuels.
#pragma once

#include <wayland-server-core.h>

#include <functional>
#include <utility>
#include <functional>

namespace opela::compositor {

template <typename Data = void>
class Listener {
 public:
  using Handler = std::move_only_function<void(Data*)>;

  Listener() = default;
  ~Listener() { disconnect(); }

  // L'adresse du wl_listener est enregistrée dans le signal : pas de copie ni de déplacement.
  Listener(const Listener&) = delete;
  Listener& operator=(const Listener&) = delete;
  Listener(Listener&&) = delete;
  Listener& operator=(Listener&&) = delete;

  void connect(wl_signal& signal, Handler handler) {
    disconnect();
    handler_ = std::move(handler);
    slot_.owner = this;
    slot_.listener.notify = &Listener::trampoline;
    wl_signal_add(&signal, &slot_.listener);
    connected_ = true;
  }

  // À appeler explicitement dans les handlers « destroy » : l'objet wlroots (et donc
  // le signal) disparaît juste après.
  void disconnect() noexcept {
    if (connected_) {
      wl_list_remove(&slot_.listener.link);
      connected_ = false;
    }
  }

 private:
  struct Slot {
    wl_listener listener{};  // doit rester le premier membre (cast depuis wl_listener*)
    Listener* owner{};
  };

  static void trampoline(wl_listener* l, void* data) {
    auto* slot = reinterpret_cast<Slot*>(l);
    if (slot->owner->handler_) {
      slot->owner->handler_(static_cast<Data*>(data));
    }
  }

  Slot slot_{};
  Handler handler_;
  bool connected_{false};
};

}  // namespace opela::compositor
