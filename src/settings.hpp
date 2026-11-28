// Réglages écrits par l'application Paramètres (<config utilisateur>/opela/desktop.ini).
#pragma once

#include <filesystem>
#include <string>

namespace opela::compositor {

struct Settings {
  std::string keyboard_layout;  // vide : disposition du système
  int repeat_rate{25};          // répétitions par seconde
  int repeat_delay{600};        // ms avant la répétition
  int mode_width{0};            // 0 : mode préféré de l'écran
  int mode_height{0};
  int mode_refresh{0};  // mHz
  double scale{1.0};
};

[[nodiscard]] std::filesystem::path settings_directory();
// Un fichier absent ou une valeur invalide donnent la valeur par défaut.
[[nodiscard]] Settings load_settings(const std::filesystem::path& file);

}  // namespace opela::compositor
