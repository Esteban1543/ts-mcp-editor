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
mod perf;
mod profiles;
mod server;
mod tools;

use clap::Parser as _;

fn main() {
    // FASE 0 (rendimiento): el binario NUNCA inicializaba tracing y todos
    // los info!/warn! se perdían. Subscriber a STDERR con EnvFilter de
    // RUST_LOG (patrón de spikes/phase0) y default que mantiene el silencio
    // global ("warn") dejando pasar el desglose de bed_conn/bed_core y las
    // métricas `perf` (target compartido con bed-core::snapshot). Se
    // instala ANTES del despacho de la CLI para no perder ningún evento.
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "warn,bed_conn=info,bed_core=info,bot_edicion=info,perf=info".into());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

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
