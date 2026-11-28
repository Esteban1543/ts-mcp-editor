//! `cargo xtask backup`: copia de seguridad del proyecto en ./.backups/ (D19, sin git).

use std::fs;
use std::process::Command;

use crate::check;

/// Excluidos del backup: generados (D14), secretos (.env de dev Y el
/// deploy/.env de producción con la key del MCP, 0.4.0) y los data dirs
/// con SECRETOS (identidades age y master.key): el `.data/` del desarrollo
/// y los volúmenes `./data` y `./deploy/data` del compose de entrega.
const EXCLUDES: &[&str] = &[
    "./target",
    "./.cache",
    "./.data",
    "./.backups",
    "./dist",
    "./.env",
    "./deploy/.env",
    "./data",
    "./deploy/data",
];

pub fn run() -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| format!("no hay cwd: {e}"))?;
    let backups = root.join(".backups");
    fs::create_dir_all(&backups).map_err(|e| format!("creando .backups: {e}"))?;

    let ts = timestamp()?;
    let out = backups.join(format!("bot-edicion-{ts}.tar.gz"));

    let mut cmd = Command::new("tar");
    cmd.arg("-czf").arg(&out);
    for ex in EXCLUDES {
        cmd.arg("--exclude").arg(ex);
    }
    cmd.arg("-C").arg(&root).arg(".");
    check(&mut cmd)?;

    let size = fs::metadata(&out)
        .map_err(|e| format!("stat {}: {e}", out.display()))?
        .len();
    println!("backup creado: {} ({})", out.display(), human(size));
    Ok(())
}

/// Marca temporal YYYYMMDD-HHMMSS; se saca de `date` para no reimplementar fechas en std.
fn timestamp() -> Result<String, String> {
    let out = Command::new("date")
        .arg("+%Y%m%d-%H%M%S")
        .output()
        .map_err(|e| format!("no se pudo ejecutar date: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "date falló: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        return Err("date devolvió una marca vacía".into());
    }
    Ok(s)
}

fn human(n: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    if n >= MIB {
        format!("{:.1} MiB", n as f64 / MIB as f64)
    } else if n >= KIB {
        format!("{:.1} KiB", n as f64 / KIB as f64)
    } else {
        format!("{n} B")
    }
}
