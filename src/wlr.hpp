// Point d'entrée unique pour les en-têtes C de wlroots.
//
// Les en-têtes wlroots ne sont pas du C++ valide tel quel : certains champs
// s'appellent `class` / `namespace` et certains paramètres utilisent `[static N]`.
// On neutralise ces mots-clés le temps de l'inclusion, après avoir inclus les
// en-têtes tiers (qui, eux, ont besoin de `static`).
#pragma once

#include <pixman.h>
#include <wayland-server-core.h>
#include <wayland-server-protocol.h>
#include <xcb/xcb.h>
#include <xkbcommon/xkbcommon.h>

#include <ctime>
#include <linux/input-event-codes.h>

#ifndef WLR_USE_UNSTABLE
#define WLR_USE_UNSTABLE
#endif

// Redéfinir des mots-clés est voulu ici (cf. en-tête du fichier).
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wkeyword-macro"
#define class class_
#define namespace namespace_
#define static

extern "C" {
#include <wlr/backend.h>
#include <wlr/backend/session.h>
#include <wlr/render/allocator.h>
#include <wlr/render/wlr_renderer.h>
#include <wlr/types/wlr_compositor.h>
#include <wlr/types/wlr_cursor.h>
#include <wlr/types/wlr_data_device.h>
#include <wlr/types/wlr_input_device.h>
#include <wlr/types/wlr_keyboard.h>
#include <wlr/types/wlr_layer_shell_v1.h>
#include <wlr/types/wlr_output.h>
#include <wlr/types/wlr_output_layout.h>
#include <wlr/types/wlr_pointer.h>
#include <wlr/types/wlr_scene.h>
#include <wlr/types/wlr_seat.h>
#include <wlr/types/wlr_subcompositor.h>
#include <wlr/types/wlr_xcursor_manager.h>
#include <wlr/types/wlr_xdg_output_v1.h>
#include <wlr/types/wlr_xdg_shell.h>
#include <wlr/util/edges.h>
#include <wlr/util/log.h>
#include <wlr/xcursor.h>
#include <wlr/xwayland.h>
}

#undef static
#undef namespace
#undef class
#pragma clang diagnostic pop
