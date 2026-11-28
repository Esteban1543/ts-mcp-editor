//! Punto de entrada del Bot Edicion.
//!
//! FASE 1 (tarea 1.6): CLI de enrolamiento, perfiles, identidad y grupos
//! protegidos. FASE 5 añadirá el subcommand `serve` (MCP) en `cli.rs`; el
//! despacho de `main` no cambia.

mod cli;
mod data;
mod enroll;
mod error;
mod http_auth;
mod live;
mod profiles;
mod server;
mod tools;

use clap::Parser as _;

fn main() {
    let cli = cli::Cli::parse();
    // Runtime multi-hilo: el actor de conexión (bed-conn, D8) vive en su
    // propia tarea tokio. FASE 5 (`serve`) reutilizará este runtime.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("crear el runtime de tokio");
    if let Err(error) = runtime.block_on(cli.run()) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
