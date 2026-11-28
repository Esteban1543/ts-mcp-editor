//! `cargo xtask qa`: puerta de calidad completa del workspace (plan §9), en orden,
//! parando en el primer paso que falla e indicando CUÁL fue.
//! `cargo fmt` NUNCA con `--all`: formatearía vendor/ (riesgo conocido); se pasa
//! la lista explícita de `-p`, construida desde los miembros del workspace.

use std::fs;
use std::process::{Command, Output};

use crate::{capture, print_tail};

/// Líneas de contexto que se muestran cuando un paso falla.
const TAIL: usize = 20;
/// Raíz del workspace: su Cargo.toml lleva el array `members`.
const ROOT_TOML: &str = "Cargo.toml";

/// Pasos de la puerta, en orden; el nombre aparece en banners y en el resumen.
const STEPS: &[&str] = &["fmt", "check", "clippy", "test", "deny"];

pub fn run() -> Result<(), String> {
    let pkgs = fmt_packages()?;
    println!(
        "qa: fmt con lista explícita de paquetes (NUNCA --all, formatearía vendor/): {}",
        pkgs.join(" ")
    );

    for (i, step) in STEPS.iter().enumerate() {
        let progreso = format!("qa [{}/{}] {}", i + 1, STEPS.len(), step);
        println!("{progreso}: ejecutando…");
        let mut cmd = match *step {
            "fmt" => fmt_cmd(&pkgs),
            "check" => {
                let mut c = Command::new("cargo");
                c.args(["check", "--workspace", "--all-targets"]);
                c
            }
            "clippy" => {
                let mut c = Command::new("cargo");
                // vendor/ está excluido del workspace: clippy no lo compila ni lo lintea.
                c.args([
                    "clippy",
                    "--workspace",
                    "--all-targets",
                    "--",
                    "-D",
                    "warnings",
                ]);
                c
            }
            "test" => {
                let mut c = Command::new("cargo");
                c.args(["test", "--workspace"]);
                c
            }
            "deny" => {
                let mut c = Command::new("cargo");
                c.args(["deny", "check", "licenses", "advisories", "bans"]);
                c
            }
            other => return Err(format!("paso desconocido en la lista STEPS: {other}")),
        };
        let out = capture(&mut cmd).map_err(|e| format!("paso {step}: {e}"))?;
        if !out.status.success() {
            println!("qa: FALLO en el paso {step}");
            print_tail(&salida(&out), TAIL);
            return Err(format!("paso {step} falló ({})", out.status));
        }
        println!("{progreso}: ok");
    }
    println!("qa: OK (fmt, check, clippy, test, deny)");
    Ok(())
}

/// Nombres de paquete para `cargo fmt -p`, en el orden del array `members` del
/// Cargo.toml raíz. Dos lecturas naives (solo std, como el resto de xtask):
/// el array `members` y el `[package] name` de cada miembro.
fn fmt_packages() -> Result<Vec<String>, String> {
    let root = fs::read_to_string(ROOT_TOML).map_err(|e| format!("leyendo {ROOT_TOML}: {e}"))?;
    parse_members(&root)
        .iter()
        .map(|member| member_name(member))
        .collect()
}

/// `cargo fmt -p <cada paquete> -- --check`: comprobación sin mutar nada.
fn fmt_cmd(pkgs: &[String]) -> Command {
    let mut cmd = Command::new("cargo");
    cmd.arg("fmt");
    for pkg in pkgs {
        cmd.arg("-p").arg(pkg);
    }
    cmd.arg("--").arg("--check");
    cmd
}

/// stdout + stderr combinados, para mostrar una cola única de contexto.
fn salida(out: &Output) -> String {
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

/// Extrae naivamente las rutas del array `members = [...]` de un Cargo.toml:
/// entradas una por línea entre `[` y `]`, sin comillas ni comas; `#` comenta.
fn parse_members(text: &str) -> Vec<String> {
    let mut members = Vec::new();
    let mut dentro = false;
    for line in text.lines() {
        let line = line.split_once('#').map_or(line, |(codigo, _)| codigo);
        let line = line.trim();
        if !dentro {
            if let Some((clave, resto)) = line.split_once('=')
                && clave.trim() == "members"
                && resto.trim().starts_with('[')
            {
                dentro = true;
            }
            continue;
        }
        if line.starts_with(']') {
            break;
        }
        let entrada = line.trim_end_matches(',').trim().trim_matches('"');
        if !entrada.is_empty() {
            members.push(entrada.to_string());
        }
    }
    members
}

/// Nombre de paquete de un miembro: primer `name = "..."` dentro de `[package]`
/// de su Cargo.toml (lectura naive, sin parser TOML).
fn member_name(path: &str) -> Result<String, String> {
    let file = format!("{path}/Cargo.toml");
    let text = fs::read_to_string(&file).map_err(|e| format!("leyendo {file}: {e}"))?;
    parse_package_name(&text).ok_or_else(|| format!("sin [package] name en {file}"))
}

fn parse_package_name(text: &str) -> Option<String> {
    let mut dentro = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            dentro = line == "[package]";
            continue;
        }
        if dentro
            && let Some((clave, valor)) = line.split_once('=')
            && clave.trim() == "name"
        {
            return Some(valor.trim().trim_matches('"').to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_members_lee_el_array_con_comentarios() {
        let toml = "[workspace]\nmembers = [\n    \"crates/a\", # propio\n    \"crates/b\",\n    \"spikes/c\",\n]\nexclude = [\"vendor\"]\n";
        assert_eq!(
            parse_members(toml),
            vec!["crates/a", "crates/b", "spikes/c"]
        );
    }

    #[test]
    fn parse_members_sin_members_da_vacio() {
        assert!(parse_members("[package]\nname = \"x\"\n").is_empty());
    }

    #[test]
    fn parse_package_name_solo_en_package() {
        let toml = "[package]\nname = \"phase0-spike\"\n\n[dev-dependencies]\nname = \"no-este\"\n";
        assert_eq!(parse_package_name(toml).as_deref(), Some("phase0-spike"));
    }
}
