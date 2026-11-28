//! `cargo xtask vendor`: reconstruye vendor/tsclientlib desde vendor/VENDOR.lock + parches.
//! El árbol vendido es GENERADO; la verdad es VENDOR.lock + vendor/patches/ (ver vendor/README.md).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::check;

/// Tarball descargado y cacheado aquí (D14: todo dentro de la carpeta).
const TARBALL: &str = ".cache/vendor.tar.gz";
/// Destino de la extracción (se borra y regenera en cada ejecución).
const DEST: &str = "vendor/tsclientlib";

#[derive(Default)]
struct Lock {
    repo: String,
    commit: String,
    url: String,
    sha256: String,
}

pub fn run() -> Result<(), String> {
    let lock = parse_lock(
        &fs::read_to_string("vendor/VENDOR.lock")
            .map_err(|e| format!("leyendo vendor/VENDOR.lock: {e}"))?,
    )?;

    fs::create_dir_all(".cache").map_err(|e| format!("creando .cache: {e}"))?;

    download(&lock)?;
    verify(&lock)?;

    // Regenerar desde cero hace la operación idempotente: los parches se aplican
    // siempre sobre el tarball limpio, nunca sobre un estado previo.
    if Path::new(DEST).exists() {
        fs::remove_dir_all(DEST).map_err(|e| format!("borrando {DEST}: {e}"))?;
    }
    fs::create_dir_all(DEST).map_err(|e| format!("creando {DEST}: {e}"))?;
    let mut tar = Command::new("tar");
    tar.arg("-xzf")
        .arg(TARBALL)
        .arg("-C")
        .arg(DEST)
        .arg("--strip-components=1");
    check(&mut tar)?;
    println!("vendor: extraído en {DEST}");

    let applied = apply_patches(DEST)?;
    match applied.len() {
        0 => println!("vendor: sin parches (vendor/patches vacío o ausente)"),
        n => println!("vendor: {} parche(s) aplicado(s): {}", n, names(&applied)),
    }
    Ok(())
}

/// KEY=VALUE por línea; `#` son comentarios; repo/commit son informativos.
fn parse_lock(text: &str) -> Result<Lock, String> {
    let mut lock = Lock::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("línea inválida en VENDOR.lock: {line}"));
        };
        let value = value.trim().to_string();
        match key.trim() {
            "repo" => lock.repo = value,
            "commit" => lock.commit = value,
            "url" => lock.url = value,
            "sha256" => lock.sha256 = value,
            // Claves desconocidas ignoradas: formato forward-compatible.
            _ => {}
        }
    }
    if lock.url.is_empty() || lock.sha256.is_empty() {
        return Err("VENDOR.lock debe definir url y sha256".into());
    }
    Ok(lock)
}

fn download(lock: &Lock) -> Result<(), String> {
    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "-o"]).arg(TARBALL).arg(&lock.url);
    check(&mut curl)?;
    println!("vendor: descargado a {TARBALL} ({})", lock.repo);
    Ok(())
}

/// Verifica el SHA-256 con sha256sum; aborta ANTES de tocar vendor/tsclientlib si no coincide.
fn verify(lock: &Lock) -> Result<(), String> {
    let out = Command::new("sha256sum")
        .arg(TARBALL)
        .output()
        .map_err(|e| format!("no se pudo ejecutar sha256sum: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sha256sum falló: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let got = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    if !got.eq_ignore_ascii_case(&lock.sha256) {
        return Err(format!(
            "SHA-256 de {TARBALL} no coincide con VENDOR.lock: esperado {}, obtenido {}",
            lock.sha256, got
        ));
    }
    println!("vendor: sha256 ok ({})", lock.sha256);
    Ok(())
}

/// Aplica vendor/patches/*.patch en orden léxico con `patch -p1`; devuelve las rutas aplicadas.
fn apply_patches(dest: &str) -> Result<Vec<PathBuf>, String> {
    let dir = Path::new("vendor/patches");
    let mut patches: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "patch"))
            .collect(),
        Err(_) => Vec::new(), // sin directorio de parches: nada que aplicar
    };
    patches.sort();

    for patch in &patches {
        let file =
            fs::File::open(patch).map_err(|e| format!("abriendo {}: {e}", patch.display()))?;
        let mut cmd = Command::new("patch");
        cmd.arg("-p1").arg("-d").arg(dest).stdin(Stdio::from(file));
        check(&mut cmd)?;
    }
    Ok(patches)
}

fn names(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string())
        })
        .collect::<Vec<_>>()
        .join(", ")
}
