# Cible sans Qt : neutralise les réglages globaux posés par qt_standard_project_setup (racine).
set(CMAKE_AUTOMOC OFF)
set(CMAKE_AUTOUIC OFF)
set(CMAKE_INSTALL_RPATH "")

find_package(PkgConfig REQUIRED)
# wlroots 0.20 (Arch) en priorité, sinon 0.18 (Debian 13).
pkg_check_modules(WLROOTS_020 IMPORTED_TARGET wlroots-0.20)
if(WLROOTS_020_FOUND)
  add_library(opela_wlroots INTERFACE)
  target_link_libraries(opela_wlroots INTERFACE PkgConfig::WLROOTS_020)
  set(OPELA_WLROOTS_API 20)
else()
  pkg_check_modules(WLROOTS_018 REQUIRED IMPORTED_TARGET wlroots-0.18)
  add_library(opela_wlroots INTERFACE)
  target_link_libraries(opela_wlroots INTERFACE PkgConfig::WLROOTS_018)
  set(OPELA_WLROOTS_API 18)
endif()
message(STATUS "wlroots API ciblée : 0.${OPELA_WLROOTS_API}")
pkg_check_modules(WAYLAND_SERVER REQUIRED IMPORTED_TARGET wayland-server)
pkg_check_modules(XKBCOMMON REQUIRED IMPORTED_TARGET xkbcommon)
pkg_check_modules(PIXMAN REQUIRED IMPORTED_TARGET pixman-1)
pkg_check_modules(XCB REQUIRED IMPORTED_TARGET xcb)
pkg_check_modules(WAYLAND_PROTOCOLS REQUIRED wayland-protocols)

pkg_get_variable(WAYLAND_PROTOCOLS_DIR wayland-protocols pkgdatadir)
find_program(WAYLAND_SCANNER wayland-scanner REQUIRED)

# wlr-layer-shell : XML fourni dans le dépôt (aucun paquet Debian ne l'installe).
set(WLR_LAYER_SHELL_XML "${PROJECT_SOURCE_DIR}/protocols/wlr-layer-shell-unstable-v1.xml")

set(PROTOCOL_DIR "${CMAKE_CURRENT_BINARY_DIR}/protocols")
file(MAKE_DIRECTORY "${PROTOCOL_DIR}")

add_custom_command(
  OUTPUT "${PROTOCOL_DIR}/xdg-shell-protocol.h"
  COMMAND "${WAYLAND_SCANNER}" server-header
          "${WAYLAND_PROTOCOLS_DIR}/stable/xdg-shell/xdg-shell.xml"
          "${PROTOCOL_DIR}/xdg-shell-protocol.h"
  DEPENDS "${WAYLAND_PROTOCOLS_DIR}/stable/xdg-shell/xdg-shell.xml"
  VERBATIM)

add_custom_command(
  OUTPUT "${PROTOCOL_DIR}/wlr-layer-shell-unstable-v1-protocol.h"
  COMMAND "${WAYLAND_SCANNER}" server-header
          "${WLR_LAYER_SHELL_XML}"
          "${PROTOCOL_DIR}/wlr-layer-shell-unstable-v1-protocol.h"
  DEPENDS "${WLR_LAYER_SHELL_XML}"
  VERBATIM)

add_custom_target(opela-compositor-protocols DEPENDS
  "${PROTOCOL_DIR}/xdg-shell-protocol.h"
  "${PROTOCOL_DIR}/wlr-layer-shell-unstable-v1-protocol.h")

add_executable(opela-compositor
  src/main.cpp
  src/server.cpp
  src/input.cpp
  src/output.cpp
  src/view.cpp
  src/layer.cpp
  src/settings.cpp
  src/window.cpp)

add_dependencies(opela-compositor opela-compositor-protocols)
target_include_directories(opela-compositor PRIVATE "${PROTOCOL_DIR}" src)
target_compile_definitions(opela-compositor PRIVATE WLR_USE_UNSTABLE OPELA_WLROOTS_API=${OPELA_WLROOTS_API})
target_link_libraries(opela-compositor PRIVATE
  opela_wlroots PkgConfig::WAYLAND_SERVER PkgConfig::XKBCOMMON
  PkgConfig::PIXMAN PkgConfig::XCB)

opela_apply_defaults(opela-compositor)
install(TARGETS opela-compositor RUNTIME DESTINATION bin)
