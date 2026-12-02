# Opela — compositeur

Compositeur Wayland + XWayland d'Opela, en Rust sur [smithay](https://github.com/Smithay/smithay) 0.7.

Sous-module `apps/compositor` d'[Opela](https://github.com/Linux-LMD/opela), à construire depuis le dépôt principal :
```
git clone --recurse-submodules https://github.com/Linux-LMD/opela.git
cargo run -p opela-compositor -- -s <commande du shell>
```

- `-s, --startup <cmd>` : lance `<cmd>` au démarrage (répétable ; après XWayland, pour hériter de `DISPLAY`).
- `-b, --backend winit|udev|auto` : par défaut, fenêtre imbriquée si `WAYLAND_DISPLAY` ou `DISPLAY` existe,
  sinon session réelle (libseat, DRM/KMS, libinput). `--no-xwayland` désactive XWayland.
- Protocoles : xdg-shell, wlr-layer-shell (zones exclusives, focus clavier), wlr-foreign-toplevel-management,
  xdg-decoration, xdg-activation, ext-session-lock, fractional-scale, viewporter, curseur, presse-papiers.
- Réglages (`desktop.ini`, via le crate `opela`) relus à chaud : disposition et répétition du clavier, mode et
  échelle de l'écran. L'écran principal est publié dans `$XDG_RUNTIME_DIR/opela/outputs.ini`.
- Traces : `RUST_LOG=opela_compositor=info`.

Dépendances d'exécution (Debian 13) : `libseat1 libinput10 libgbm1 libegl1 libgles2 libxkbcommon0 libdrm2
libudev1 libdisplay-info2 libgl1-mesa-dri xwayland`.
