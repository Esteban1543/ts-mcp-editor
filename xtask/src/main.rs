//! xtask: tareas auxiliares del proyecto, sin dependencias externas (solo std).
//! Uso: `cargo run -p xtask -- <comando>` (los comandos shellan a curl/tar/patch/sha256sum/date,
//! que están disponibles en el contenedor dev, decisión D13).

mod backup;
mod live;
mod qa;
mod vendor;

use std::process::Command;

const USAGE: &str = "uso: cargo run -p xtask -- <comando>

comandos:
  backup   crea ./.backups/bot-edicion-<ts>.tar.gz del proyecto, excluyendo
           target/ .cache/ .data/ .bench-data/ .backups/ dist/ data/ .env y
           .env.dev (decisión D19; data/ lleva master.key e identidades age
           del compose de la raíz)
   live    suites LIVE en serie (--test-threads=1): bed-conn, bed-core y
           bot-edicion; exige el fixture arriba
           (docker compose -f dev.compose.yml up -d teaspeak)
  qa       puerta de calidad completa, en orden y parando en el primer fallo:
           fmt --check por paquete (nunca --all: vendor/), cargo check
           --workspace --all-targets, clippy -D warnings, cargo test --workspace
           y cargo deny check licenses advisories bans
  vendor   descarga el tarball fijado en vendor/VENDOR.lock, verifica su
           SHA-256, lo extrae en vendor/tsclientlib y aplica
           vendor/patches/*.patch en orden léxico

puentes a perf-lab (Fase 1 del plan de rendimiento; --help del bin):
  seed     datos sintéticos [mcp-test] para el fixture local
  bench    benchmark HTTP del MCP local";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("backup") => backup::run(),
        Some("bench") => passthrough_perf_lab("bench", &args[1..]),
        Some("live") => live::run(),
        Some("qa") => qa::run(),
        Some("seed") => passthrough_perf_lab("seed", &args[1..]),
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

/// Puente a un bin de `perf-lab`: `cargo run -p perf-lab --bin <bin> -- <args>`.
/// La salida va EN VIVO (hereda stdio: seed/bench son largos y muestran
/// progreso); el código de salida del bin se propaga.
fn passthrough_perf_lab(bin: &str, args: &[String]) -> Result<(), String> {
    let mut cmd = Command::new("cargo");
    cmd.arg("run")
        .arg("-p")
        .arg("perf-lab")
        .arg("--bin")
        .arg(bin)
        .arg("--")
        .args(args);
    let status = cmd
        .status()
        .map_err(|e| format!("no se pudo ejecutar `{cmd:?}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("perf-lab {bin} terminó con {status}"))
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
