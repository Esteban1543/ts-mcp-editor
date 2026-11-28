//! `cargo xtask live`: suites LIVE en serie, con `--test-threads=1`, parando en
//! la primera que falla y mostrando la cola de su salida.
//! Requiere el fixture ARRIBA: `docker compose -f compose.dev.yaml up -d teaspeak`.

use std::process::Command;

use crate::{capture, print_tail};

/// Líneas de contexto cuando una suite falla.
const TAIL: usize = 20;
/// Suites live, en orden; el nombre aparece en banners y en el resumen final.
const SUITES: &[&str] = &["bed-conn", "bed-core", "bot-edicion"];
/// Clave de privilegio: su PRESENCIA habilita las pruebas reales de cli_live.
const PRIVILEGE_KEY: &str = "BOT_EDICION_PRIVILEGE_KEY";

pub fn run() -> Result<(), String> {
    println!(
        "live: se requiere el fixture ARRIBA (docker compose -f compose.dev.yaml up -d teaspeak);"
    );
    println!("live: cada suite puede tardar ~1-2 min; se ejecutan en serie con --test-threads=1.");

    let mut counts: Vec<String> = Vec::new();
    for (i, suite) in SUITES.iter().enumerate() {
        if *suite == "bot-edicion" {
            // Solo se consulta la PRESENCIA de la variable; nunca se lee ni
            // imprime su valor. Sin ella cli_live hace SKIP: se cuenta como pase.
            let nota = if std::env::var(PRIVILEGE_KEY).is_ok() {
                "presente"
            } else {
                "ausente (cli_live hará SKIP: se cuenta como pase)"
            };
            println!("live: {PRIVILEGE_KEY} {nota}");
        }
        let progreso = format!("live [{}/{}] {}", i + 1, SUITES.len(), suite);
        println!("{progreso}: ejecutando…");
        let mut cmd = Command::new("cargo");
        cmd.arg("test")
            .arg("-p")
            .arg(suite)
            .arg("--features")
            .arg("live")
            .arg("--")
            .arg("--test-threads=1");
        let out = capture(&mut cmd).map_err(|e| format!("suite {suite}: {e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            println!("live: FALLO en la suite {suite}");
            let mut text = stdout.into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            print_tail(&text, TAIL);
            let prueba = failed_test(&text)
                .map(|t| format!(", prueba {t}"))
                .unwrap_or_default();
            return Err(format!("suite {suite} falló ({}){prueba}", out.status));
        }
        let passed = passed_count(&stdout);
        println!("{progreso}: ok ({passed} pruebas)");
        counts.push(passed);
    }
    println!(
        "live: OK (bed-conn {}, bed-core {}, bot-edicion {})",
        counts[0], counts[1], counts[2]
    );
    Ok(())
}

/// Pruebas pasadas de una suite: suma de los "N passed" de cada línea
/// `test result: ok. N passed; …` (parse mínimo; `?` si no hay ninguna).
fn passed_count(stdout: &str) -> String {
    let mut total: u64 = 0;
    let mut visto = false;
    for line in stdout.lines() {
        let Some(resto) = line.trim().strip_prefix("test result: ok. ") else {
            continue;
        };
        let Some((n, _)) = resto.split_once(" passed") else {
            continue;
        };
        if let Ok(n) = n.trim().parse::<u64>() {
            total += n;
            visto = true;
        }
    }
    if visto { total.to_string() } else { "?".into() }
}

/// Nombre de la primera prueba marcada `... FAILED` en la salida (naive).
fn failed_test(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(nombre) = line.trim().strip_suffix(" ... FAILED")
            && let Some(nombre) = nombre.trim().strip_prefix("test ")
        {
            return Some(nombre.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passed_count_suma_las_lineas_de_resultado() {
        let out = "test result: ok. 3 passed; 0 failed; 0 ignored\n\
                   test result: ok. 4 passed; 0 failed; 1 ignored\n";
        assert_eq!(passed_count(out), "7");
    }

    #[test]
    fn passed_count_sin_resultados_da_interrogante() {
        assert_eq!(passed_count("nada que ver"), "?");
    }

    #[test]
    fn failed_test_saca_el_nombre_de_la_prueba() {
        let out = "test conexiones::algo ... FAILED\nother line\n";
        assert_eq!(failed_test(out).as_deref(), Some("conexiones::algo"));
    }
}
