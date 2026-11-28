//! xtask: tareas auxiliares del proyecto, sin dependencias externas (solo std).
//! Uso: `cargo run -p xtask -- <comando>` (los comandos shellan a curl/tar/patch/sha256sum/date,
//! que están disponibles en el contenedor dev, decisión D13).

mod backup;
mod dist;
mod live;
mod qa;
mod vendor;

use std::process::Command;

const USAGE: &str = "uso: cargo run -p xtask -- <comando>

comandos:
  backup   crea ./.backups/bot-edicion-<ts>.tar.gz del proyecto, excluyendo
           target/ .cache/ .data/ .backups/ dist/ data/ deploy/data/ y .env
           (decisión D19; data/ y deploy/data/ llevan master.key e
           identidades age del compose de entrega)
  dist     HOST: construye la imagen de producción (docker build, Dockerfile
           con vendor+release dentro) y arma el entregable D16 en
           dist/bot-edicion-<versión>/: imagen .tar.gz, compose.yaml,
           .env.example y SHA256SUMS. Requiere docker en el PATH (se compila
           en dev con `cargo build --release -p xtask` y se ejecuta en el host)
   live    suites LIVE en serie (--test-threads=1): bed-conn, bed-core y
           bot-edicion; exige el fixture arriba
           (docker compose -f compose.dev.yaml up -d teaspeak)
  qa       puerta de calidad completa, en orden y parando en el primer fallo:
           fmt --check por paquete (nunca --all: vendor/), cargo check
           --workspace --all-targets, clippy -D warnings, cargo test --workspace
           y cargo deny check licenses advisories bans
  vendor   descarga el tarball fijado en vendor/VENDOR.lock, verifica su
           SHA-256, lo extrae en vendor/tsclientlib y aplica
           vendor/patches/*.patch en orden léxico";

fn main() {
    let res = match std::env::args().nth(1).as_deref() {
        Some("backup") => backup::run(),
        Some("dist") => dist::run(),
        Some("live") => live::run(),
        Some("qa") => qa::run(),
        Some("vendor") => vendor::run(),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(1);
        }
    };
    if let Err(e) = res {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

/// Ejecuta un comando capturando su salida; error legible (stderr incluido) si falla.
pub(crate) fn check(cmd: &mut Command) -> Result<(), String> {
    let out = cmd.output().map_err(|e| {
        format!(
            "no se pudo ejecutar {}: {e}",
            cmd.get_program().to_string_lossy()
        )
    })?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "`{cmd:?}` falló ({}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr).trim(),
    ))
}

/// Ejecuta un comando capturando stdout y stderr por separado, para poder
/// mostrar la cola de cualquiera de los dos cuando falla.
pub(crate) fn capture(cmd: &mut Command) -> Result<std::process::Output, String> {
    cmd.output().map_err(|e| {
        format!(
            "no se pudo ejecutar {}: {e}",
            cmd.get_program().to_string_lossy()
        )
    })
}

/// Imprime por stderr las últimas `n` líneas de `text`: contexto mínimo de un fallo.
pub(crate) fn print_tail(text: &str, n: usize) {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    for line in &lines[start..] {
        eprintln!("{line}");
    }
}
