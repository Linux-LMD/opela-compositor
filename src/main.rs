#![allow(irrefutable_let_patterns)]

mod cursor;
mod foreign_toplevel;
mod grabs;
mod handlers;
mod input;
mod outputs;
mod render;
mod shell;
mod state;
mod udev;
mod winit;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
pub use state::Opela;

const USAGE: &str = "Usage : opela-compositor [options]
  -s, --startup <cmd>   lance <cmd> au démarrage (répétable)
  -b, --backend <b>     winit (fenêtre imbriquée) | udev (session réelle) | auto (défaut)
      --no-xwayland     ne démarre pas XWayland
  -h, --help            affiche cette aide";

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    Winit,
    Udev,
}

struct Args {
    startup: Vec<String>,
    backend: Option<BackendKind>,
    xwayland: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        startup: vec![],
        backend: None,
        xwayland: true,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-s" | "--startup" => args.startup.push(it.next().ok_or("-s demande une commande")?),
            "-b" | "--backend" => {
                args.backend = match it.next().ok_or("-b demande un backend")?.as_str() {
                    "winit" => Some(BackendKind::Winit),
                    "udev" => Some(BackendKind::Udev),
                    "auto" => None,
                    other => return Err(format!("backend inconnu : {other}")),
                }
            }
            "--no-xwayland" => args.xwayland = false,
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("option inconnue : {other}")),
        }
    }
    Ok(args)
}

/// Lance `cmd` via le shell ; un fil attend sa fin pour ne pas laisser de zombie.
pub fn spawn(cmd: &str) {
    match std::process::Command::new("/bin/sh").arg("-c").arg(cmd).spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("opela-compositor : impossible de lancer « {cmd} » : {e}"),
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("opela-compositor : {e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    match tracing_subscriber::EnvFilter::try_from_default_env() {
        Ok(filter) => tracing_subscriber::fmt().with_env_filter(filter).init(),
        Err(_) => tracing_subscriber::fmt().init(),
    }
    if let Err(e) = run(args) {
        eprintln!("opela-compositor : {e}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let mut event_loop: EventLoop<'static, Opela> = EventLoop::try_new()?;
    let display: Display<Opela> = Display::new()?;
    let mut state = Opela::new(&mut event_loop, display);

    // Session graphique déjà présente (Wayland ou X11) : on s'y imbrique, sinon on prend le matériel.
    let nested = std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some();
    let kind = args.backend.unwrap_or(if nested {
        BackendKind::Winit
    } else {
        BackendKind::Udev
    });
    match kind {
        BackendKind::Winit => winit::init(&mut event_loop, &mut state)?,
        BackendKind::Udev => udev::init(&mut event_loop, &mut state)?,
    }

    // Les commandes de démarrage attendent XWayland (pour hériter de DISPLAY), au plus une fois.
    state.startup = args.startup;
    if args.xwayland {
        state.start_xwayland();
    } else {
        state.run_startup();
    }

    event_loop.run(None, &mut state, |_| {})?;
    Ok(())
}
