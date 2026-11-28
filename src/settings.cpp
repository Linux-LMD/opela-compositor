#include "settings.hpp"

#include <algorithm>
#include <charconv>
#include <cstdlib>
#include <fstream>
#include <string_view>

namespace opela::compositor {

namespace {

// Lit un nombre au début de text et avance au-delà ; false si text n'en commence pas par un.
template <typename T>
bool read_number(std::string_view& text, T& value) {
  const auto [end, error] = std::from_chars(text.data(), text.data() + text.size(), value);
  if (error != std::errc{}) return false;
  text.remove_prefix(static_cast<std::size_t>(end - text.data()));
  return true;
}

// « 1920x1080@60000 »
void parse_mode(std::string_view text, Settings& settings) {
  int width = 0;
  int height = 0;
  int refresh = 0;
  if (!read_number(text, width) || !text.starts_with('x')) return;
  text.remove_prefix(1);
  if (!read_number(text, height) || !text.starts_with('@')) return;
  text.remove_prefix(1);
  if (!read_number(text, refresh) || width <= 0 || height <= 0) return;
  settings.mode_width = width;
  settings.mode_height = height;
  settings.mode_refresh = refresh;
}

}  // namespace

std::filesystem::path settings_directory() {
  if (const char* config = std::getenv("XDG_CONFIG_HOME"); config != nullptr && config[0] == '/') {
    return std::filesystem::path{config} / "opela";
  }
  const char* home = std::getenv("HOME");
  return std::filesystem::path{home != nullptr ? home : "/"} / ".config" / "opela";
}

Settings load_settings(const std::filesystem::path& file) {
  Settings settings;
  std::ifstream input{file};
  std::string line;
  std::string section;
  while (std::getline(input, line)) {
    if (line.starts_with('[') && line.ends_with(']')) {
      section = line.substr(1, line.size() - 2);
      continue;
    }
    const auto equals = line.find('=');
    if (equals == std::string::npos) continue;
    const std::string key = section + '/' + line.substr(0, equals);
    std::string_view value = std::string_view{line}.substr(equals + 1);
    if (value.size() >= 2 && value.starts_with('"') && value.ends_with('"')) {
      value = value.substr(1, value.size() - 2);
    }

    int number = 0;
    double real = 0;
    std::string_view rest = value;
    if (key == "keyboard/layout") {
      settings.keyboard_layout = value;
    } else if (key == "keyboard/repeatRate" && read_number(rest, number)) {
      settings.repeat_rate = std::clamp(number, 0, 100);
    } else if (key == "keyboard/repeatDelay" && read_number(rest, number)) {
      settings.repeat_delay = std::clamp(number, 100, 2000);
    } else if (key == "display/mode") {
      parse_mode(value, settings);
    } else if (key == "display/scale" && read_number(rest, real)) {
      settings.scale = std::clamp(real, 0.5, 3.0);
    }
  }
  return settings;
}

}  // namespace opela::compositor
