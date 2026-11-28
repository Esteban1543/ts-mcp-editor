//! Flujo de enrolamiento del EDITOR (tarea 1.6; puerto a producción del
//! spike 0.3, ver `spikes/phase0/README.md` § "Enrollment (0.3)").
//!
//! 0.3.0: el núcleo SIN consola vive en [`enroll_core`] — recibe la
//! identidad y la key YA resueltas, reporta el progreso por una closure y
//! devuelve un [`EnrollOutcome`] (los avisos no fatales van a la vez por
//! pantalla y en `EnrollOutcome.warnings`). La tool MCP `server_connect`
//! (ola 2 de 0.3.0) lo reutiliza tal cual. [`run`] es la casquilla CLI:
//! valida flags y nickname, lee la key por env/stdin (D7) e imprime el
//! resumen final.
//!
//! La passphrase age se resuelve con `data::master_key_resolved` (env →
//! `<dir>/master.key` → auto-generación): enrolar ya NO exige `.env`.
//!
//! La privilege key entra SOLO por `BOT_EDICION_PRIVILEGE_KEY` o stdin
//! (decisión D7): NO existe argumento CLI para la key y su valor jamás se
//! imprime, se loguea o se guarda (el fork redacta `token=` en el log de
//! comandos, parche 0006; bed-conn no activa el log de comandos). El núcleo
//! la recibe por parámetro y jamás la copia a warnings, errores ni outcome
//! (los errores del protocolo citan error ids, no el token).
//!
//! Pasos (en [`enroll_core`]):
//!
//! 1. sesión 1: cliente propio (ver `live::own_client_info`), grupos ANTES
//!    (`servergroupsbyclientid`; como guest el grupo por defecto es
//!    implícito y el server responde 1281 Empty = sin grupos explícitos),
//!    consumo de la key (`privilegekeyuse`; el 3857 "ya usada" se informa y
//!    se continúa porque la identidad puede seguir siendo admin), grupos
//!    DESPUÉS con nombres; otorgados = diff;
//! 2. cierre limpio + sesión 2 con la MISMA identidad: los otorgados deben
//!    persistir;
//! 3. identidad CIFRADA con age en `<data>/profiles/<nombre>/identity.age`
//!    (passphrase de `master_key_resolved`, D18) y alta/actualización del
//!    perfil en `profiles.toml` con `protected_server_groups` = otorgados
//!    (decisión G2).

use std::path::Path;

use bed_conn::codec::CommandBuilder;
use bed_conn::connection::ConnectParams;
use bed_conn::error::TsError;
use bed_conn::identity::Identity;
use bed_conn::secrets::AgeFileStore;

use crate::cli::EnrollArgs;
use crate::data;
use crate::error::CliError;
use crate::live;
use crate::profiles;

/// Límite D8 por defecto (comandos/s) para un perfil nuevo; un re-enrolamiento
/// conserva el que ya tuviera el perfil.
const DEFAULT_RATE_CMDS_PER_SEC: u32 = 4;
/// Probes simultáneos por defecto para un perfil nuevo.
const DEFAULT_PROBE_CONCURRENCY: u32 = 3;
/// Máximo de caracteres del nickname COMPLETO del EDITOR: el protocolo
/// limita el nickname a 30 y el servidor real (1.4.22) lo rechaza con 1538
/// "invalid parameter extra_msg=client_nickname" si se pasa. Validarlo
/// antes de conectar evita un error críptico en el cable.
const MAX_NICKNAME_CHARS: usize = 30;

/// Valida el prefijo de nickname del EDITOR y devuelve el prefijo RECORTADO
/// (MAJOR 3 del review 0.3.0): el prefijo no puede quedar vacío tras trim y
/// el nickname resultante (`live::editor_nickname`, prefijo + " (EDITOR)")
/// no puede superar [`MAX_NICKNAME_CHARS`]. Es la validación COMPARTIDA por
/// la CLI ([`run`]) y la tool `server_connect` — que la aplica ANTES de
/// enrolar y sin tocar la red (fallar rápido, jamás un 1538 en el cable).
pub fn validate_nickname_prefix(prefix: &str) -> Result<String, CliError> {
    let prefix = prefix.trim();
    if prefix.is_empty() {
        return Err(CliError::Message(
            "the nickname prefix cannot be empty (the EDITOR nickname is \
             '<prefix> (EDITOR)') / Spanish: el prefijo de nickname no puede \
             quedar vacío (el nickname del EDITOR es '<prefijo> (EDITOR)')"
                .to_owned(),
        ));
    }
    let nickname = live::editor_nickname(prefix);
    let len = nickname.chars().count();
    if len > MAX_NICKNAME_CHARS {
        return Err(CliError::Message(format!(
            "the EDITOR nickname would be too long: '{nickname}' ({len} characters; \
             max {MAX_NICKNAME_CHARS}). Shorten the nickname prefix (the ' (EDITOR)' \
             suffix adds 9) / Spanish: el nickname del EDITOR resultaría demasiado \
             largo: '{nickname}' ({len} caracteres; máximo {MAX_NICKNAME_CHARS}). \
             Acorta el prefijo de nickname (el sufijo ' (EDITOR)' aporta 9)"
        )));
    }
    Ok(prefix.to_owned())
}

/// Resultado del enrolamiento (todo lo que hoy imprime `run()`): lo consume
/// la CLI para el resumen final y la tool MCP `server_connect` (ola 2) para
/// su respuesta.
///
/// SEGURIDAD: ningún campo lleva la privilege key ni material de la
/// identidad — no existe campo para ella y las `warnings` se construyen de
/// literales y errores del protocolo (ids, sin el token).
#[derive(Debug, Clone, serde::Serialize)]
pub struct EnrollOutcome {
    pub profile_name: String,
    pub host: String,
    pub port: u16,
    /// Modo de handshake que ganó la sesión 1. Se serializa con el naming
    /// lowercase del modelo de perfiles (`ClientMode` de bed-conn no tiene
    /// serde a propósito, ver `connection.rs`).
    #[serde(serialize_with = "serialize_client_mode")]
    pub mode_used: bed_conn::connection::ClientMode,
    /// Grupos otorgados por la key (diff antes/después), con nombres.
    pub granted: Vec<(u32, String)>,
    /// Protegidos G2 que quedan fijados en el perfil.
    pub protected_server_groups: Vec<u32>,
    /// La key se consumió con éxito (false = 3857 ya usada / import sin key).
    pub key_used: bool,
    /// Avisos no fatales (los que hoy van intercalados por pantalla).
    pub warnings: Vec<String>,
}

/// Serializa el modo de conexión (bed-conn) con el naming lowercase del
/// modelo de perfiles: mapeamos a `profiles::ClientMode`, que sí deriva
/// `Serialize` (el enum de bed-conn declara expresamente "aquí NO hay serde").
fn serialize_client_mode<S: serde::Serializer>(
    mode: &bed_conn::connection::ClientMode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mapped = match mode {
        bed_conn::connection::ClientMode::Auto => profiles::ClientMode::Auto,
        bed_conn::connection::ClientMode::Teaspeak => profiles::ClientMode::Teaspeak,
        bed_conn::connection::ClientMode::Ts3 => profiles::ClientMode::Ts3,
    };
    serde::Serialize::serialize(&mapped, serializer)
}

/// Diff de grupos: los de `after` cuyo sgid NO estaba en `ids_before`
/// (los otorgados por la key; orden de la respuesta del server).
fn granted_groups(ids_before: &[u32], after: &[(u32, String)]) -> Vec<(u32, String)> {
    after
        .iter()
        .filter(|(sgid, _)| !ids_before.contains(sgid))
        .cloned()
        .collect()
}

/// Protegidos G2 que quedan fijados en el perfil: los otorgados por la key;
/// si no hubo diff (import sin key o key ya consumida con identidad ya
/// admin), los explícitos actuales.
fn protected_groups(granted: &[(u32, String)], after: &[(u32, String)]) -> Vec<u32> {
    if granted.is_empty() {
        after.iter().map(|(sgid, _)| *sgid).collect()
    } else {
        granted.iter().map(|(sgid, _)| *sgid).collect()
    }
}

/// Aviso no fatal: sale por el canal de progreso (pantalla en la CLI) Y se
/// añade a `warnings` para el [`EnrollOutcome`] (tool futura).
fn aviso(warnings: &mut Vec<String>, progress: Option<&dyn Fn(&str)>, mensaje: String) {
    if let Some(progress) = progress {
        progress(&mensaje);
    }
    warnings.push(mensaje);
}

/// Núcleo de enrolamiento SIN consola (0.3.0): identidad, key, prefijo y
/// modo llegan YA resueltos por el llamador; el progreso sale por
/// `progress` (`None` = silencioso; la CLI pasa `Some(&|msg| println!("{msg}"))`
/// para conservar el UX de hoy). NO lee stdin, NO lee la env de la key y
/// jamás imprime ni devuelve el valor de la key.
///
/// El llamador debe garantizar el contrato previo de la CLI: nombre de
/// perfil validado (`data::validate_profile_name`) y nickname dentro del
/// límite del protocolo ([`validate_nickname_prefix`], que es justo lo que
/// `run` y `server_connect` aplican ANTES de llamar aquí).
///
/// Cifra la identidad y da de alta el perfil con la passphrase de
/// `data::master_key_resolved(dir)`: quien llame sin `.env` auto-generará
/// `<dir>/master.key`. La resolución va ANTES de tocar la red: fallar
/// rápido sin consumir la key.
///
/// La firma es contrato de la ola 2 (la tool `server_connect` la llama
/// exactamente así), de ahí el allow de `too_many_arguments`.
#[allow(clippy::too_many_arguments)]
pub async fn enroll_core(
    dir: &Path,
    profile_name: &str,
    host: &str,
    port: u16,
    identity: &Identity,
    privilege_key: Option<&str>,
    nickname_prefix: &str,
    client_mode: crate::profiles::ClientMode,
    progress: Option<&dyn Fn(&str)>,
) -> Result<EnrollOutcome, CliError> {
    let name = profile_name;
    let address = format!("{host}:{port}");
    let nickname = live::editor_nickname(nickname_prefix);

    let report = |message: &str| {
        if let Some(progress) = progress {
            progress(message);
        }
    };

    // Perfil previo (re-enrolamiento): se conservan sus límites D8/probes.
    // Lectura CONSISTENTE (MAJOR 2): puede solaparse con otro escritor de
    // `profiles.toml`; el cerrojo evita ver un TOML a medio guardar.
    let existing = data::read_profiles_consistent(dir)?;
    let (rate, probe_concurrency) = existing
        .get(name)
        .map(|p| (p.rate_limit_cmds_per_sec, p.probe_concurrency))
        .unwrap_or((DEFAULT_RATE_CMDS_PER_SEC, DEFAULT_PROBE_CONCURRENCY));

    // Passphrase age ANTES de tocar la red: fallar rápido sin consumir la
    // key (contrato nuevo: sin .env se auto-genera `<dir>/master.key`).
    let master_key = data::master_key_resolved(dir)?;

    let mut warnings: Vec<String> = Vec::new();

    report(&format!("enrolando el perfil '{name}' → {address}"));
    let params = ConnectParams::new(&address, &nickname, identity.clone())
        .client_mode(client_mode.into())
        .rate_limit_cmds_per_sec(rate);

    // ---- sesión 1: GUEST (o admin previo si importamos) + consumo de la key
    let con = live::connect_with_retries(&params, "sesión 1").await?;
    let mode_used = con.client_mode_used();
    report(&format!("· sesión 1 conectada (modo usado: {mode_used:?})"));

    let own = match live::own_client_info(&con, &nickname, identity).await {
        Ok(own) => Some(own),
        Err(error) => {
            aviso(
                &mut warnings,
                progress,
                format!(
                    "  aviso: sin cliente propio todavía ({error}); se reintentará tras la key"
                ),
            );
            None
        }
    };
    let cldbid = own.as_ref().and_then(|o| o.cldbid);

    let mut groups_before: Vec<(u32, String)> = Vec::new();
    if let Some(cldbid) = cldbid {
        match live::query_server_groups(&con, cldbid).await {
            Ok(groups) => groups_before = groups,
            // Guest: el grupo por defecto es IMPLÍCITO → 1281 Empty = sin
            // grupos explícitos; quedan los del cliente propio (vista viva).
            Err(TsError::Empty { .. }) => {}
            Err(error) => {
                aviso(
                    &mut warnings,
                    progress,
                    format!(
                        "  aviso: servergroupsbyclientid falló ({error}); \
                         grupos ANTES desde la vista del cliente propio"
                    ),
                );
                if let Some(own) = &own {
                    groups_before = live::groups_without_names(&own.server_groups);
                }
            }
        }
    }
    report(&format!(
        "· grupos antes: {}",
        live::fmt_groups(&groups_before)
    ));

    let mut key_used = false;
    match privilege_key {
        Some(token) => {
            report("· consumiendo la privilege key (privilegekeyuse)…");
            let cmd = CommandBuilder::new("privilegekeyuse").arg("token", token);
            match con.exec(&cmd).await {
                Ok(_) => {
                    key_used = true;
                    report("  key aceptada por el server (error id=0)");
                }
                // 3857: key ya consumida (re-enrolamiento o key reutilizada):
                // se continúa; la re-consulta decide si ya éramos admin.
                Err(TsError::TokenUseLimitReached) => aviso(
                    &mut warnings,
                    progress,
                    "  LA KEY YA FUE USADA (id 3857, token use limit): se continúa; \
                     si la identidad ya era admin, la re-consulta lo confirma"
                        .to_owned(),
                ),
                // El error del protocolo cita error ids; el token jamás se
                // añade al mensaje.
                Err(error) => {
                    let _ = con.disconnect().await;
                    return Err(CliError::Message(format!(
                        "el server rechazó la privilege key: {error}; genera una key nueva y reintenta"
                    )));
                }
            }
        }
        None => {
            // Solo alcanzable con --import-identity: sin key, la identidad ya
            // debe ser admin.
            live::ensure_admin_like(
                &groups_before,
                "la identidad importada no parece admin y no hay privilege key disponible",
            )?;
        }
    }

    // cldbid si faltaba (ya admin tras la key: la consulta es fiable ahora).
    let cldbid = match cldbid {
        Some(cldbid) => cldbid,
        None => {
            let own = live::own_client_info(&con, &nickname, identity)
                .await
                .map_err(|error| {
                    CliError::Message(format!(
                        "sin cliente propio ni antes ni después de la key: {error}"
                    ))
                })?;
            let Some(cldbid) = own.cldbid else {
                let _ = con.disconnect().await;
                return Err(CliError::Message(
                    "el server no devolvió client_database_id: no se puede verificar el enrolamiento"
                        .to_owned(),
                ));
            };
            cldbid
        }
    };

    // Grupos DESPUÉS (con nombres); otorgados = diff.
    let ids_before: Vec<u32> = groups_before.iter().map(|(sgid, _)| *sgid).collect();
    let groups_after = if key_used {
        live::wait_groups_changed(&con, cldbid, &ids_before).await?
    } else {
        live::query_server_groups(&con, cldbid)
            .await
            .map_err(|error| CliError::Message(format!("servergroupsbyclientid: {error}")))?
    };
    report(&format!(
        "· grupos después: {}",
        live::fmt_groups(&groups_after)
    ));

    if groups_after.is_empty() {
        let _ = con.disconnect().await;
        return Err(CliError::Message(
            "el enrolamiento no se pudo verificar: la identidad quedó sin grupos explícitos \
             (¿key inválida o ya consumida sin ser admin?); genera una key nueva (ts-reset) y reintenta"
                .to_owned(),
        ));
    }
    let granted = granted_groups(&ids_before, &groups_after);
    let protected = protected_groups(&granted, &groups_after);
    // Sin key consumida y sin diff solo se llega con identidad importada ya
    // en el server (con key fresca la identidad nueva siempre tendría diff
    // o grupos vacíos): la re-verificación de admin es la misma de siempre.
    if !key_used {
        live::ensure_admin_like(
            &groups_after,
            "la identidad importada no parece admin y no hay privilege key disponible",
        )?;
    }

    // ---- cierre limpio y sesión 2: persistencia de los otorgados
    con.disconnect()
        .await
        .map_err(|error| CliError::Message(format!("cierre de la sesión 1: {error}")))?;
    report("· sesión 2: reconectando con la MISMA identidad (persistencia)…");
    let con2 = live::connect_with_retries(&params, "sesión 2 (persistencia)").await?;
    let own2 = match live::own_client_info(&con2, &nickname, identity).await {
        Ok(own2) => Some(own2),
        Err(error) => {
            aviso(
                &mut warnings,
                progress,
                format!("  aviso: sin cliente propio tras reconectar ({error})"),
            );
            None
        }
    };
    let mut groups_persist: Vec<(u32, String)> = Vec::new();
    if let Some(own2) = &own2 {
        groups_persist = match own2.cldbid {
            Some(cldbid2) => match live::query_server_groups(&con2, cldbid2).await {
                Ok(groups) if !groups.is_empty() => groups,
                _ => live::groups_without_names(&own2.server_groups),
            },
            None => live::groups_without_names(&own2.server_groups),
        };
    }
    con2.disconnect()
        .await
        .map_err(|error| CliError::Message(format!("cierre de la sesión 2: {error}")))?;

    let ids_persist: Vec<u32> = groups_persist.iter().map(|(sgid, _)| *sgid).collect();
    let missing: Vec<u32> = protected
        .iter()
        .filter(|sgid| !ids_persist.contains(sgid))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(CliError::Message(format!(
            "los grupos otorgados {missing:?} NO persistieron tras reconectar (grupos vistos: {ids_persist:?})"
        )));
    }
    report(&format!(
        "· grupos tras reconectar: {}",
        live::fmt_groups(&groups_persist)
    ));

    // ---- identidad cifrada (D18) + perfil (G2)
    let identity_path = data::identity_file(dir, name);
    AgeFileStore
        .save(
            &identity_path,
            bed_conn::identity::export_string(identity).as_bytes(),
            &master_key,
        )
        .map_err(|error| CliError::Message(format!("guardando la identidad cifrada: {error}")))?;

    // Alta/actualización del perfil (G2) ATÓMICA (MAJOR 2 del review 0.3.0):
    // la carga + inserción + validación + guardado ocurren AQUÍ, al FINAL y
    // bajo el cerrojo de persistencia ([`data::update_profiles`]), sobre el
    // estado FRESCO del disco; los límites previos (rate/probes) se releen
    // del estado fresco (un re-enrolamiento conserva los que ya tuviera el
    // perfil; uno nuevo toma los defaults de arriba).
    data::update_profiles(dir, |all| {
        let (rate_final, probes_final) = match all.get(name) {
            Some(previo) => (previo.rate_limit_cmds_per_sec, previo.probe_concurrency),
            None => (rate, probe_concurrency),
        };
        all.profiles.insert(
            name.to_owned(),
            profiles::Profile {
                host: host.to_owned(),
                port,
                client_mode,
                nickname_prefix: nickname_prefix.to_owned(),
                rate_limit_cmds_per_sec: rate_final,
                probe_concurrency: probes_final,
                protected_server_groups: protected.clone(),
            },
        );
        Ok(())
    })?;

    Ok(EnrollOutcome {
        profile_name: name.to_owned(),
        host: host.to_owned(),
        port,
        mode_used,
        granted,
        protected_server_groups: protected,
        key_used,
        warnings,
    })
}

/// Ejecuta `bot-edicion enroll` (CLI): casquilla sobre [`enroll_core`].
///
/// Aquí vive TODO lo de consola/CLI: validación de flags y del nickname,
/// construcción de la identidad (fresca o `--import-identity`), lectura de
/// la key por env/stdin (D7, `read_privilege_key`) y el resumen final; el
/// progreso intermedio sale por la closure `progress` que le pasa al núcleo
/// (mismo UX que antes de extraer el núcleo).
pub async fn run(args: EnrollArgs) -> Result<(), CliError> {
    let name = data::validate_profile_name(&args.profile)?;
    let dir = data::data_dir();
    let prefix = args
        .nickname_prefix
        .clone()
        .unwrap_or_else(|| data::DEFAULT_NICKNAME_PREFIX.to_owned());
    // El protocolo limita el nickname a 30 caracteres; el servidor real
    // (1.4.22) lo rechaza con 1538 "invalid parameter extra_msg=client_nickname"
    // si se pasa. Validarlo aquí evita un error críptico en el cable
    // (validación COMPARTIDA con la tool `server_connect`, MAJOR 3).
    let prefix = validate_nickname_prefix(&prefix)?;
    let mode: profiles::ClientMode = args
        .client_mode
        .map(profiles::ClientMode::from)
        .unwrap_or_default();

    // Identidad: export TS3 en claro (--import-identity, p. ej. un admin
    // preexistente) o fresca.
    let imported = args.import_identity.is_some();
    let identity = match &args.import_identity {
        Some(path) => {
            let text = std::fs::read_to_string(path).map_err(|error| {
                CliError::Message(format!("leyendo la identidad {}: {error}", path.display()))
            })?;
            bed_conn::identity::from_export_string(&text).map_err(|error| {
                CliError::Message(format!(
                    "el archivo {} no es una identidad TS3 válida: {error}",
                    path.display()
                ))
            })?
        }
        None => bed_conn::identity::create(),
    };

    // La key SOLO por env o stdin (D7); con import es opcional.
    let key = read_privilege_key()?;
    if key.is_none() && !imported {
        return Err(CliError::Message(format!(
            "sin privilege key: un enrolamiento nuevo la exige (variable {} o una línea por stdin)",
            data::PRIVILEGE_KEY_ENV
        )));
    }

    let outcome = enroll_core(
        &dir,
        &name,
        &args.host,
        args.port,
        &identity,
        key.as_deref(),
        &prefix,
        mode,
        Some(&|message| println!("{message}")),
    )
    .await?;

    // ---- resumen (formato idéntico al previo al núcleo; la key jamás
    // aparece: no se imprime ni su valor ni su origen)
    let address = format!("{}:{}", args.host, args.port);
    let identity_path = data::identity_file(&dir, &name);
    println!();
    println!("== enrolamiento OK ==");
    println!(
        "  perfil:            {name} ({address}, modo usado {:?})",
        outcome.mode_used
    );
    println!(
        "  grupos otorgados:  {}",
        live::fmt_groups(&outcome.granted)
    );
    println!(
        "  protegidos G2:     {:?} (solo modificables por CLI)",
        outcome.protected_server_groups
    );
    println!(
        "  identidad cifrada: {} (age, 0600)",
        identity_path.display()
    );
    println!(
        "  perfiles:          {}",
        data::profiles_toml(&dir).display()
    );
    Ok(())
}

/// Lee la privilege key: primero `BOT_EDICION_PRIVILEGE_KEY`; si falta, una
/// línea de stdin (sin ocultación de eco: el programa no toca la tty; el
/// valor jamás se imprime ni se loguea).
///
/// `Ok(None)` = no hay key disponible (env ausente y stdin vacío/cerrado);
/// solo es aceptable para `--import-identity` ya admin.
fn read_privilege_key() -> Result<Option<String>, CliError> {
    if let Ok(key) = std::env::var(data::PRIVILEGE_KEY_ENV) {
        let key = key.trim().to_owned();
        if !key.is_empty() {
            println!(
                "· privilege key: leída de {} ({} caracteres; el valor no se muestra)",
                data::PRIVILEGE_KEY_ENV,
                key.chars().count()
            );
            return Ok(Some(key));
        }
    }
    eprintln!(
        "· privilege key: no está en {}; escríbela y pulsa Enter (una línea):",
        data::PRIVILEGE_KEY_ENV
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let key = line.trim().to_owned();
    if key.is_empty() {
        println!("  stdin sin key: no hay privilege key disponible");
        return Ok(None);
    }
    Ok(Some(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- lógica pura extraída del núcleo (el flujo de red lo cubre
    // `tests/cli_live.rs` contra el fixture real; aquí no hay fakes) ----

    /// MAJOR 3 (review 0.3.0): la validación compartida del prefijo — el
    /// vacío (o sólo blancos) se rechaza; el nickname resultante debe caber
    /// en los 30 caracteres del protocolo; el prefijo válido se devuelve
    /// RECORTADO.
    #[test]
    fn validate_nickname_prefix_rechaza_vacio_y_largo() {
        // Vacío y sólo blancos: rechazo con mensaje accionable.
        for vacio in ["", "   ", "\t\n"] {
            let error = validate_nickname_prefix(vacio).expect_err("prefijo vacío");
            let mensaje = error.to_string();
            assert!(
                mensaje.contains("empty") && mensaje.contains("vacío"),
                "bilingüe y claro: {mensaje}"
            );
        }

        // Prefijo válido: se devuelve recortado y el nickname cabe.
        assert_eq!(
            validate_nickname_prefix("  Bot Edicion ").expect("prefijo válido"),
            "Bot Edicion"
        );
        // El máximo exacto: 21 chars de prefijo → 30 de nickname.
        let justo = "a".repeat(21);
        assert_eq!(
            validate_nickname_prefix(&justo).expect("21 chars cabe justo"),
            justo
        );

        // Demasiado largo (25 de prefijo → 34 de nickname): error claro y
        // accionable que nombra el límite y el sufijo.
        let error = validate_nickname_prefix(&"a".repeat(25)).expect_err("demasiado largo");
        let mensaje = error.to_string();
        assert!(
            mensaje.contains("30") && mensaje.contains("EDITOR"),
            "mensaje con el límite y el sufijo: {mensaje}"
        );
        assert!(
            mensaje.contains("Shorten") && mensaje.contains("Acorta"),
            "bilingüe accionable: {mensaje}"
        );
    }

    /// Otorgados = diff por sgid antes/después.
    #[test]
    fn granted_groups_es_el_diff_de_antes_a_despues() {
        let guest = (8u32, String::new());
        let admin = (9u32, "Server Admin".to_owned());

        // Enrolamiento fresco con key aceptada: guest → admin.
        let despues = [guest.clone(), admin.clone()];
        assert_eq!(granted_groups(&[8], &despues), vec![admin.clone()]);

        // Key YA USADA (3857) y la identidad ya era admin: sin diff.
        assert!(granted_groups(&[8, 9], &despues).is_empty());

        // Import sin key (o 3857 sin diff): before == after → sin otorgados.
        let ya_admin = [admin.clone()];
        assert!(granted_groups(&[9], &ya_admin).is_empty());

        // El orden de la respuesta del server se conserva.
        let despues2 = [admin.clone(), guest];
        assert_eq!(granted_groups(&[8], &despues2), vec![admin]);
    }

    /// Protegidos G2: los otorgados; sin diff, los explícitos actuales.
    #[test]
    fn protected_groups_cae_a_los_actuales_si_no_hubo_diff() {
        let admin = (9u32, "Server Admin".to_owned());

        // Con diff: solo los otorgados por la key quedan protegidos.
        let granted = [admin.clone()];
        let despues = [admin, (43u32, "Otro".to_owned())];
        assert_eq!(protected_groups(&granted, &despues), vec![9]);

        // Import sin key (o 3857 sin diff): los explícitos actuales, todos.
        assert_eq!(protected_groups(&[], &despues), vec![9, 43]);
    }

    /// El outcome se serializa para la tool futura y NO lleva rastro de la
    /// privilege key: por diseño no existe campo para ella (el núcleo la
    /// recibe por parámetro y jamás la copia a warnings ni errores; los
    /// errores del protocolo citan error ids, no el token). El canario del
    /// test lo documenta: serializar un outcome cualquiera nunca puede
    /// revelar el valor que el llamador manejó.
    #[test]
    fn outcome_serializa_sin_rastro_de_la_key() {
        const KEY_CANARIA: &str = "KEY-CANARIA-de-prueba-4f3a";

        let outcome = EnrollOutcome {
            profile_name: "local".to_owned(),
            host: "teaspeak".to_owned(),
            port: 9987,
            mode_used: bed_conn::connection::ClientMode::Auto,
            granted: vec![(9, "Server Admin".to_owned())],
            protected_server_groups: vec![9],
            key_used: true,
            warnings: vec![
                "  aviso: sin cliente propio todavía (x); se reintentará tras la key".to_owned(),
            ],
        };
        let json = serde_json::to_string(&outcome).expect("serializar el outcome");
        assert!(
            !json.contains(KEY_CANARIA),
            "el outcome jamás debe llevar la key: {json}"
        );

        let value: serde_json::Value = serde_json::from_str(&json).expect("JSON válido");
        assert_eq!(value["profile_name"], "local");
        assert_eq!(value["host"], "teaspeak");
        assert_eq!(value["port"], 9987);
        assert_eq!(value["key_used"], true);
        assert_eq!(value["protected_server_groups"], serde_json::json!([9]));
        assert_eq!(value["granted"], serde_json::json!([[9, "Server Admin"]]));
        assert_eq!(value["warnings"].as_array().map(Vec::len), Some(1));
        // El modo usa el naming lowercase del modelo de perfiles.
        assert_eq!(value["mode_used"], "auto");

        let mut outcome_teaspeak = outcome;
        outcome_teaspeak.mode_used = bed_conn::connection::ClientMode::Teaspeak;
        let json_teaspeak = serde_json::to_string(&outcome_teaspeak).expect("serializar");
        assert!(
            json_teaspeak.contains("\"mode_used\":\"teaspeak\""),
            "naming lowercase esperado: {json_teaspeak}"
        );
    }
}
