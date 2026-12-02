//! Réglages d'affichage tirés de `desktop.ini` et publication de l'écran principal dans
//! `<XDG_RUNTIME_DIR>/opela/outputs.ini` (lu par Paramètres, voir `opela::display`).

use std::{fs, path::PathBuf};

/// Mode demandé : largeur, hauteur, rafraîchissement (mHz).
pub type ModeSpec = (i32, i32, i32);

/// « 1920x1080@60000 » ; `None` si le texte est vide ou invalide.
pub fn parse_mode(text: &str) -> Option<ModeSpec> {
    let (w, rest) = text.split_once('x')?;
    let (h, r) = rest.split_once('@')?;
    let (w, h, r) = (w.parse().ok()?, h.parse().ok()?, r.parse().ok()?);
    (w > 0 && h > 0).then_some((w, h, r))
}

/// Contenu de `outputs.ini` pour l'écran principal.
pub fn outputs_text(name: &str, width: i32, height: i32, modes: &[ModeSpec]) -> String {
    let list = modes
        .iter()
        .map(|(w, h, r)| format!("{w}x{h}@{r}"))
        .collect::<Vec<_>>()
        .join(",");
    format!("[output]\nname={name}\nwidth={width}\nheight={height}\nmodes={list}\n")
}

/// Publie l'écran principal ; remplacement atomique pour que le lecteur ne voie jamais un
/// fichier à moitié écrit.
pub fn publish_outputs(name: &str, width: i32, height: i32, modes: &[ModeSpec]) {
    let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return;
    };
    let dir = PathBuf::from(runtime).join("opela");
    let text = outputs_text(name, width, height, modes);
    let tmp = dir.join("outputs.ini.tmp");
    let result = fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&tmp, text))
        .and_then(|()| fs::rename(&tmp, dir.join("outputs.ini")));
    if let Err(e) = result {
        tracing::error!("écriture de outputs.ini impossible : {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modes() {
        assert_eq!(parse_mode("1920x1080@60000"), Some((1920, 1080, 60000)));
        assert_eq!(parse_mode(""), None);
        assert_eq!(parse_mode("0x0@1"), None);
        assert_eq!(parse_mode("axb@c"), None);
    }

    #[test]
    fn formats_file() {
        assert_eq!(
            outputs_text("X-1", 800, 600, &[(800, 600, 60000), (640, 480, 59940)]),
            "[output]\nname=X-1\nwidth=800\nheight=600\nmodes=800x600@60000,640x480@59940\n"
        );
    }
}
