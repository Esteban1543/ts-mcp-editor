//! `cargo xtask dist`: construye la imagen de producción y arma el paquete
//! entregable en dist/ (tarea 6.1, D16): imagen .tar.gz + compose.yaml +
//! .env.example + SHA256SUMS.
//!
//! Se ejecuta en el HOST (docker build/save no viven en el contenedor dev,
//! D13). El binario xtask es std-only: se compila en dev
//! (`cargo build --release -p xtask`) y corre igual en el host, donde docker
//! está disponible.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::check;

/// Prefijo de la línea de imagen en deploy/compose.yaml: al copiar al paquete
/// se reemplaza el tag por la versión real del workspace.
const IMAGE_MARKER: &str = "image: bot-edicion:";

pub fn run() -> Result<(), String> {
    let version = workspace_version()?;
    let tag = format!("bot-edicion:{version}");
    let dir = format!("dist/bot-edicion-{version}");
    let base = format!("bot-edicion-{version}-image");

    // (a) Build de la imagen. Contexto = la carpeta del proyecto; el
    // .dockerignore deja fuera target/ .cache/ .data/ .backups/ dist/ y .env
    // (al build no entra ningún dato de dev ni secreto). La imagen regenera
    // el fork vendido y compila release dentro de sus propias capas.
    println!("dist: construyendo {tag} (release completo; la primera vez tarda minutos)…");
    check(
        Command::new("docker")
            .args([
                "build",
                "-f",
                "docker/Dockerfile",
                "--build-arg",
                &format!("BOT_EDICION_VERSION={version}"),
                "-t",
                &tag,
                ".",
            ])
            .current_dir("."),
    )?;

    // Paquete fresco: nunca sobre restos de un dist anterior.
    if Path::new(&dir).exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("borrando {dir} anterior: {e}"))?;
    }
    fs::create_dir_all(&dir).map_err(|e| format!("creando {dir}: {e}"))?;

    // (b) docker save | gzip (mismo artefacto, en dos pasos con `check`).
    let tar = format!("{dir}/{base}.tar");
    check(Command::new("docker").args(["save", "--output", &tar, &tag]))?;
    check(Command::new("gzip").args(["-9", "-f", &tar]))?;
    let image_tgz = format!("{dir}/{base}.tar.gz");

    // (c) compose + .env.example, con el tag de imagen fijado a esta versión.
    let compose = fs::read_to_string("deploy/compose.yaml")
        .map_err(|e| format!("leyendo deploy/compose.yaml: {e}"))?;
    let compose = con_tag(&compose, &version)?;
    fs::write(format!("{dir}/compose.yaml"), &compose)
        .map_err(|e| format!("escribiendo {dir}/compose.yaml: {e}"))?;
    fs::copy("deploy/.env.example", format!("{dir}/.env.example"))
        .map_err(|e| format!("copiando deploy/.env.example: {e}"))?;

    // (d) SHA256SUMS del paquete.
    write_sums(
        &dir,
        &[&format!("{base}.tar.gz"), "compose.yaml", ".env.example"],
    )?;

    // Resumen: rutas + tamaños.
    let bytes_imagen = imagen_bytes(&tag)?;
    println!("dist: OK (versión {version})");
    println!("  imagen docker:  {tag} ({})", human(bytes_imagen));
    println!("  imagen tar.gz:  {image_tgz} ({})", tam(&image_tgz)?);
    println!("  compose:        {dir}/compose.yaml");
    println!("  env ejemplo:    {dir}/.env.example");
    println!("  checksums:      {dir}/SHA256SUMS");
    println!("  para probar:    docker load -i {image_tgz}");
    Ok(())
}

/// Versión del workspace: `version = "…"` dentro de `[workspace.package]`
/// (lectura naive, sólo std, como el resto de xtask).
fn workspace_version() -> Result<String, String> {
    let text = fs::read_to_string("Cargo.toml").map_err(|e| format!("leyendo Cargo.toml: {e}"))?;
    let mut dentro = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            dentro = line == "[workspace.package]";
            continue;
        }
        if dentro
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "version"
        {
            let value = value.trim().trim_matches('"');
            if !value.is_empty() {
                return Ok(value.to_owned());
            }
        }
    }
    Err("Cargo.toml: no encontré `version = \"…\"` en [workspace.package]".into())
}

/// Copia del compose con el tag de `image: bot-edicion:<tag>` fijado a la
/// versión del paquete (conserva la sangría de la línea original).
fn con_tag(compose: &str, version: &str) -> Result<String, String> {
    let mut out = String::with_capacity(compose.len());
    let mut visto = false;
    for line in compose.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(IMAGE_MARKER) {
            let indent = &line[..line.len() - trimmed.len()];
            out.push_str(&format!("{indent}image: bot-edicion:{version}\n"));
            visto = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !visto {
        return Err(format!(
            "deploy/compose.yaml no tiene ninguna línea `{IMAGE_MARKER}<tag>`: \
             el paquete quedaría con un tag equivocado"
        ));
    }
    Ok(out)
}

/// Escribe <dir>/SHA256SUMS con el hash de cada fichero (sha256sum, la misma
/// herramienta que usa `vendor`). Líneas `<hash>  <fichero>` relativas al dir.
fn write_sums(dir: &str, files: &[&str]) -> Result<(), String> {
    let mut lines = Vec::with_capacity(files.len());
    for file in files {
        let out = Command::new("sha256sum")
            .arg(file)
            .current_dir(dir)
            .output()
            .map_err(|e| format!("no se pudo ejecutar sha256sum: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "sha256sum falló para {file}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        lines.push(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    fs::write(format!("{dir}/SHA256SUMS"), lines.join("\n") + "\n")
        .map_err(|e| format!("escribiendo {dir}/SHA256SUMS: {e}"))
}

/// Tamaño de la imagen en bytes: `docker image inspect --format {{.Size}}`.
fn imagen_bytes(tag: &str) -> Result<u64, String> {
    let out = Command::new("docker")
        .args(["image", "inspect", tag, "--format", "{{.Size}}"])
        .output()
        .map_err(|e| format!("no se pudo ejecutar docker: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "docker image inspect {tag} falló: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .map_err(|_| "docker no devolvió un tamaño numérico".to_owned())
}

/// Tamaño en disco de un fichero del paquete.
fn tam(path: &str) -> Result<String, String> {
    let n = fs::metadata(path)
        .map_err(|e| format!("stat {path}: {e}"))?
        .len();
    Ok(human(n))
}

/// Bytes legibles (igual formato que backup.rs).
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
