//! La matriz 0.4: familias A–L contra el fixture local.
//!
//! Orden de ejecución (no coincide 1:1 con la letra de la matriz porque
//! algunas familias comparten entidades `[mcp-test]`; cada registro lleva
//! su familia):
//!
//! 1. Admin conecta (identidad enrolada, sgid 9, hwid propio por sesión).
//! 2. D (permissionlist COMPLETO) — primero: el catálogo sobrevive a todo.
//! 3. A (canales) — crea `[mcp-test] root` y `[mcp-test] sub`; borra el
//!    sub (hijo primero). El root sobrevive para D2/E/F/L y se borra en la
//!    limpieza.
//! 4. B (grupos de servidor) — crea `[mcp-test] grp`, rename, permlist,
//!    lote de 10 permisos, addclient/delclient, copia+borrado de la
//!    copia. El grp original sobrevive hasta H y se borra en H (B-final).
//! 5. C (permisos de cliente sobre nuestro propio cldbid).
//! 6. D2 (permget/permfind/permoverview + límites de clones).
//! 7. Throwaway (identidad temporal, PRUEBA hwid default vs propio).
//! 8. E (tokens) — consume la key desde el desechable.
//! 9. F (clientes DB) + L (suscripciones) sobre el desechable.
//! 10. G (serveredit reescribiendo el mismo valor).
//! 11. H (permisos exclusivos TeaSpeak, uno a uno) + borrado del grupo.
//! 12. F-final (clientdbdelete del desechable) + I (negativas: guest con
//!     «danza» de desconexión del admin si el límite de clones lo exige,
//!     y del admin) + M (clientinfo/version).
//! 13. Limpieza (canales hijos-primero, grupos, tokens) — corre SIEMPRE.
//! 14. J (antiflood) y K (límite de conexiones por IP) — solo modo
//!     teaspeak y solo si el núcleo fue bien.
//! 15. Barrido final de clientes DB desechables + verificación fresca de
//!     CERO `[mcp-test]` (4 listados + clientdbfind).

use std::collections::HashSet;

use futures::future::join_all;
use tsclientlib::Identity;

use super::guard::CapsGuard;
use super::redact::redact_line;
use super::report;
use super::session::{Arg, CmdOutcome, CmdSpec, Role, Session, arg_of, parse_error_line};
use super::{
    AntifloodReport, CapsRun, CmdRecord, IpLimitReport, LONG_TIMEOUT, TEST_PREFIX, Verdict,
};
use crate::{Args, ClientMode, load_or_create_identity, save_identity};

// Los helpers de listado y resolución de ids también los usa la tarea
// 0.4R contra el servidor real (mismo protocolo, mismas respuestas).

/// Los 5 permisos exclusivos de TeaSpeak (familia H, GO de 0.5):
/// (permsid, valor).
const TEASPEAK_EXCLUSIVE: [(&str, &str); 5] = [
    ("b_client_music_create_temporary", "1"),
    ("b_playlist_create", "1"),
    ("b_video_screen", "1"),
    ("i_client_max_channels", "10"),
    ("b_client_query_create", "1"),
];

/// 5 permisos «normales» para el lote de 10 de la familia B.
const BATCH_REGULAR: [(&str, &str); 5] = [
    ("b_channel_create_temporary", "1"),
    ("b_channel_create_permanent", "1"),
    ("i_channel_needed_join_power", "10"),
    ("i_client_talk_power", "25"),
    ("b_client_is_priority_speaker", "1"),
];

/// Tasa (cmd/s) por fase del ramp de antiflood (familia J).
const FLOOD_RATES: [f64; 8] = [2.0, 4.0, 8.0, 16.0, 32.0, 48.0, 64.0, 96.0];
/// Duración de cada fase del ramp.
const FLOOD_PHASE_SECS: f64 = 3.0;
/// Tope de comandos del ramp (seguridad del fixture).
const FLOOD_MAX_COMMANDS: usize = 2500;

pub(crate) async fn run_matrix(args: &Args) -> Result<(), String> {
    let identity = load_or_create_identity(&args.identity)?;
    let uid = identity.key().to_pub().get_uid();
    let uid_prefix: String = uid.chars().take(10).collect();
    eprintln!(
        "[caps] identidad {} (uid {uid_prefix}…)",
        args.identity.display()
    );

    // ---------- desechable (F/L/E) ANTES que el admin ----------
    // Evidencia 0.4: TeaSpeak rechaza una conexión invitado con
    // `error id=521 too many clones already connected (ip)` si OTRA
    // conexión de la misma IP se unió hace pocos segundos (ventana ~30 s;
    // ver K2). Conectando el desechable PRIMERO entra sin rechazo; el
    // admin (SA) entra después sin problema.
    let throwaway = connect_throwaway(args).await;

    // ---------- sesión admin (matriz A–H) ----------
    let mut admin = Session::connect(
        args,
        identity.clone(),
        args.client_mode,
        &format!("{TEST_PREFIX} caps-admin"),
        Role::Admin,
    )
    .await
    .map_err(|e| format!("conectando el admin: {}", e.display))?;
    let (own_cldbid, own_clid, groups, _cg) = admin.own_summary()?;
    eprintln!(
        "[caps] admin: cldbid={own_cldbid} clid={own_clid} grupos={groups:?} (debe incluir 9)"
    );
    if !groups.contains(&9) {
        return Err(
            "la identidad NO es Server Admin (sgid 9): la inscripción de 0.3 no está activa. \
             RECOVERY: scripts/ts-reset.sh + enrolar UNA vez con la key nueva"
                .into(),
        );
    }
    // El nivel de la identidad ya es definitivo tras conectar: persistirla
    // YA (las reconexiones internas de la matriz recargan del disco).
    if let Some(id) = admin.con.get_options().get_identity() {
        save_identity(&args.identity, id)?;
    }

    let mut guard = CapsGuard {
        own_cldbid,
        default_cid: Some(admin.default_channel()?),
        ..Default::default()
    };
    guard.allowed_clids.insert(own_clid);

    let server_version = admin_server_version(&admin)?;
    let mut run = CapsRun::new(args.client_mode, server_version);
    run.connect_burst = admin.burst_lines();

    // Registrar el desechable en el guard + evidencia de su conexión.
    let res = match throwaway {
        Some((s, cldbid)) => {
            let clid = s.own_summary().map(|(_, clid, _, _)| clid).unwrap_or(0);
            guard.disposable_cldbids.insert(cldbid);
            guard.allowed_clids.insert(clid);
            eprintln!("[caps] desechable: cldbid={cldbid} clid={clid}");
            note(
                &mut run,
                "F. DB clients",
                "throwaway conectado (antes que el admin)",
                format!(
                    "cldbid={cldbid}: conectó sin rechazo siendo la primera conexión de la \
                     IP; el admin entró después (límite de clones: ver K2)"
                ),
            );
            matrix_families(
                args,
                &mut run,
                &mut admin,
                &mut guard,
                &uid,
                uid_prefix,
                Some((s, cldbid)),
            )
            .await
        }
        None => {
            note(
                &mut run,
                "F. DB clients",
                "WARN sin desechable",
                "no conectó ni siendo el primero: se saltan E(consumo)/L/F-final".into(),
            );
            matrix_families(
                args, &mut run, &mut admin, &mut guard, &uid, uid_prefix, None,
            )
            .await
        }
    };

    // Por si la librería subió el nivel en alguna reconexión.
    if let Some(id) = admin.con.get_options().get_identity() {
        let _ = save_identity(&args.identity, id);
    }

    // Los artifacts se escriben SIEMPRE (aunque una familia fallara): la
    // evidencia parcial — sobre todo el permissionlist capturado en D1 —
    // es el producto de la tarea. El error (si lo hubo) se devuelve
    // después.
    if let Err(e) = report::write_all(&run) {
        eprintln!("[caps] WARN escribiendo artifacts: {e}");
    }
    // Desconexión LIMPIA del admin al terminar (también en error): una
    // conexión abandonada sin clientdisconnect sobrevive en el server
    // hasta su flush-timeout (~30 s) y sigue contando para el límite de
    // clones por IP del SIGUIENTE run (evidencia: throwaway 521 tras un
    // run previo).
    let outcome = match res {
        Err(e) => Err(e),
        Ok(()) if !run.cleanup.clean => {
            Err("quedaron entidades [mcp-test] tras la limpieza".to_string())
        }
        Ok(()) => Ok(()),
    };
    println!("== caps (modo {}) completado ==", args.client_mode.name());
    println!(
        "  registros: {} | permissionlist: {} permisos, {} límites de grupo",
        run.records.len(),
        run.permissionlist.perms.len(),
        run.permissionlist.boundaries.len()
    );
    println!(
        "  limpieza: {}",
        if run.cleanup.clean {
            "cero [mcp-test]"
        } else {
            "HAY RESTOS"
        }
    );
    let _ = admin.disconnect().await;
    outcome
}

async fn matrix_families(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
    uid: &str,
    uid_prefix: String,
    throwaway: Option<(Session, u64)>,
) -> Result<(), String> {
    let mut throwaway = throwaway;

    // Núcleo A–M: los errores se registran pero NO saltan la limpieza.
    let core = families_core(args, run, admin, guard, uid, uid_prefix, &mut throwaway).await;
    if let Err(e) = &core {
        eprintln!("[caps] WARN una familia falló ({e}); la limpieza corre igualmente");
    }

    // Limpieza de entidades SIEMPRE (disciplina dura).
    if let Err(e) = family_cleanup(run, admin, guard).await {
        eprintln!("[caps] WARN limpieza falló: {e}");
    }

    // J/K solo si el núcleo fue bien (y solo en modo teaspeak).
    let jk = if core.is_ok() && args.client_mode == ClientMode::Teaspeak {
        match family_antiflood(args, run, admin, guard).await {
            Ok(()) => family_ip_limit(args, run, guard).await,
            Err(e) => Err(e),
        }
    } else {
        Ok(())
    };
    // La tormenta de conexiones de K deja la conexión del admin «sorda»
    // (el server deja de ACKear sus paquetes: resends ×32 y drops con
    // underflow del lado del server — evidencia 0.4, hasta ~1 min): se
    // RECONECTA el admin antes de la limpieza final para partir de un
    // socket limpio, y se espera a que el server se asiente.
    if args.client_mode == ClientMode::Teaspeak {
        note(
            run,
            "Cleanup",
            "reconexión del admin tras J/K",
            "socket limpio antes del barrido final (la tormenta de conexiones de K satura la \
             conexión del admin en el server)"
                .into(),
        );
        reconnect_admin(args, run, admin, guard).await?;
    }
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;

    // Barrido final de clientes DB desechables (guest-neg, flood-guest,
    // ip-*) + verificación fresca de CERO [mcp-test] en todo.
    let _ = family_db_sweep(run, admin, guard).await;
    final_verification(run, admin, guard).await?;
    core.or(jk)
}

/// Familias A–I + L + M (todo lo que usa la sesión admin de la matriz y
/// sus invitados desechables).
async fn families_core(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
    uid: &str,
    uid_prefix: String,
    throwaway: &mut Option<(Session, u64)>,
) -> Result<(), String> {
    // D1 (permissionlist) PRIMERO: el catálogo es la base del resto y
    // sobrevive a cualquier fallo posterior.
    family_permission_catalog(run, admin, guard).await?;

    let root_cid = family_channels(run, admin, guard).await?;
    let grp_sgid = family_server_groups(run, admin, guard).await?;
    family_client_perms(run, admin, guard).await?;
    family_permission_queries(run, admin, guard, root_cid).await?;

    family_tokens(
        run,
        admin,
        guard,
        throwaway.as_mut().map(|(t, _)| t),
        grp_sgid,
    )
    .await?;
    family_db_clients(run, admin, guard, uid, uid_prefix).await?;
    match (&mut *throwaway, root_cid) {
        (Some((t, _)), Some(root)) => {
            let tw_clid = t.own_summary().map(|(_, clid, _, _)| clid).unwrap_or(0);
            family_subscriptions(run, admin, guard, t, root, tw_clid).await?;
        }
        _ => note(
            run,
            "L. Subscriptions",
            "WARN saltada",
            "sin desechable o sin canal [mcp-test]".into(),
        ),
    }
    family_server_edit(run, admin, guard).await?;
    family_exclusive_perms(run, admin, guard, grp_sgid).await?;

    // Cierre del desechable + F-final (clientdbdelete SOLO del desechable).
    if let Some((mut t, _)) = throwaway.take() {
        let _ = t.disconnect().await;
    }
    family_db_delete(run, admin, guard).await?;

    // I: negativas como GUEST (con desconexión del admin si el server
    // rechaza al invitado por límite de clones) + negativas del admin.
    family_negative(args, run, admin, guard, root_cid).await?;

    // M: evidencia extra (clientinfo / version).
    family_misc_evidence(run, admin, guard).await?;
    Ok(())
}

/// Conecta el desechable con la PRUEBA del límite de clones: 1er intento
/// con el hardware id DEFAULT de tsclientlib (una constante compartida
/// por TODAS las conexiones de la librería, incluida la del admin), 2º
/// con hwid distinto por sesión. Devuelve la sesión viva o None (con la
/// evidencia registrada en ambos casos).
/// Conecta el desechable (identidad temporal nivel 8, hwid propio).
/// Va PRIMERO (antes que el admin) para no chocar con el límite de clones
/// por IP (521). La PRUEBA completa del límite (rechazo + ventana) vive en
/// K2. Devuelve la sesión viva con su cldbid.
async fn connect_throwaway(args: &Args) -> Option<(Session, u64)> {
    let identity = Identity::create();
    let session = Session::connect(
        args,
        identity,
        args.client_mode,
        &format!("{TEST_PREFIX} throwaway"),
        Role::Throwaway,
    )
    .await;
    let s = match session {
        Ok(s) => s,
        Err(e) => {
            // El rechazo se registra como evidencia cuando `run` exista
            // (run_matrix anota el WARN); aquí solo el resumen.
            eprintln!(
                "[caps] WARN el desechable no conectó ({}): se saltan E(consumo)/L/F-final",
                e.display
            );
            return None;
        }
    };
    match s.own_summary() {
        Ok((cldbid, _, _, _)) => Some((s, cldbid)),
        Err(_) => None,
    }
}

/// Registra un rechazo de CONEXIÓN (handshake) como registro con la línea
/// `error` sintetizada: la evidencia del rechazo no pasa por la cinta.
fn record_refusal(
    run: &mut CapsRun,
    family: &'static str,
    label: &str,
    e: &super::session::ConnectFailure,
    notes: Vec<String>,
) {
    match &e.refusal {
        Some((_id, _msg, line)) => {
            let line = line.clone();
            run.push(CmdRecord {
                family,
                label: label.into(),
                cmd: "(handshake, sin comando)".into(),
                verdict: parse_error_line(&line).unwrap_or(Verdict::Timeout),
                response: vec![line],
                notes,
            });
        }
        None => note(
            run,
            family,
            label,
            format!("fallo de conexión sin rechazo explícito: {}", e.display),
        ),
    }
}

/// Versión del server desde el Book (para los artifacts).
fn admin_server_version(admin: &Session) -> Result<String, String> {
    let book = admin
        .con
        .get_state()
        .map_err(|e| format!("get_state: {e}"))?;
    Ok(book.server.version.clone())
}

// ---------- helpers de registro ----------

/// Envía un comando (guard ANTES de enviar), registra su evidencia y
/// devuelve el resultado. Vale para CUALQUIER sesión de la matriz.
async fn step(
    session: &mut Session,
    guard: &CapsGuard,
    run: &mut CapsRun,
    family: &'static str,
    label: &str,
    spec: &CmdSpec,
) -> Result<CmdOutcome, String> {
    let rendered = spec.render(true);
    let outcome = session.send(spec, guard).await?;
    let rec = CmdRecord {
        family,
        label: label.into(),
        cmd: rendered,
        verdict: outcome.verdict.clone(),
        response: outcome.raw_in.iter().map(|l| redact_line(l)).collect(),
        notes: outcome
            .events
            .iter()
            .map(|e| format!("mensaje parseado: {e}"))
            .collect(),
    };
    run.push(rec);
    permid_note(run, family, label);
    Ok(outcome)
}

/// Añade una nota que resuelve `failed_permid=N` al NOMBRE del permiso
/// usando el `permissionlist` capturado en D1 (mapeo id→nombre que Fase 1
/// necesita para los errores 2568).
fn permid_note(run: &mut CapsRun, family: &'static str, label: &str) {
    let Some(Verdict::Error {
        failed_permid: Some(permid),
        ..
    }) = run.records.last().map(|r| r.verdict.clone())
    else {
        return;
    };
    let name = run
        .permissionlist
        .perms
        .iter()
        .find(|p| p.id == Some(u64::from(permid)))
        .map(|p| p.name.clone());
    let note_text = match name {
        Some(n) => format!("failed_permid={permid} → permiso {n:?} (permissionlist D1)"),
        None => format!("failed_permid={permid} sin mapeo en el permissionlist capturado"),
    };
    note(run, family, &format!("{label} (permid)"), note_text);
}

/// Envía con la línea de comando ya redactada a mano (para valores que
/// `render` no conoce, p. ej. `pattern=<uid>`).
async fn step_custom_cmd(
    session: &mut Session,
    guard: &CapsGuard,
    run: &mut CapsRun,
    family: &'static str,
    label: &str,
    spec: &CmdSpec,
    cmd_line: String,
) -> Result<CmdOutcome, String> {
    let outcome = session.send(spec, guard).await?;
    let rec = CmdRecord {
        family,
        label: label.into(),
        cmd: cmd_line,
        verdict: outcome.verdict.clone(),
        response: outcome.raw_in.iter().map(|l| redact_line(l)).collect(),
        notes: Vec::new(),
    };
    run.push(rec);
    Ok(outcome)
}

/// Registra un hecho que no es un comando (notas de familia).
fn note(run: &mut CapsRun, family: &'static str, label: &str, text: String) {
    run.push(CmdRecord {
        family,
        label: label.into(),
        cmd: String::new(),
        verdict: Verdict::Ok,
        response: Vec::new(),
        notes: vec![text],
    });
}

// ---------- listados (resolución de ids + fallback Book) ----------
// pub(crate): compartidos con la tarea 0.4R (servidor real).

/// `(cid, nombre)` actuales: `channellist` explícito con fallback al Book.
pub(crate) async fn list_channels(
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<Vec<(u64, String)>, String> {
    let spec = CmdSpec::new("channellist");
    let out = admin.send(&spec, guard).await?;
    let mut found = Vec::new();
    for line in &out.raw_in {
        if line.starts_with("channellist ") || line.starts_with("channellist|") {
            found.extend(parts_of(line, &["cid", "channel_name"]));
        }
    }
    // Fallback: el Book (árbol del burst de conexión).
    if found.is_empty()
        && let Ok(book) = admin.con.get_state()
    {
        for ch in book.channels.values() {
            found.push((ch.id.0, ch.name.clone()));
        }
    }
    Ok(found)
}

/// `(sgid, nombre)` actuales: `servergrouplist` con fallback al Book.
pub(crate) async fn list_server_groups(
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<Vec<(u64, String)>, String> {
    let spec = CmdSpec::new("servergrouplist");
    let out = admin.send(&spec, guard).await?;
    let mut found = Vec::new();
    for line in &out.raw_in {
        if line.starts_with("notifyservergrouplist") {
            found.extend(parts_of(line, &["sgid", "name"]));
        }
    }
    if found.is_empty()
        && let Ok(book) = admin.con.get_state()
    {
        for g in book.server_groups.values() {
            found.push((g.id.0, g.name.clone()));
        }
    }
    Ok(found)
}

/// `(cgid, nombre)` actuales: `channelgrouplist` con fallback al Book.
pub(crate) async fn list_channel_groups(
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<Vec<(u64, String)>, String> {
    let spec = CmdSpec::new("channelgrouplist");
    let out = admin.send(&spec, guard).await?;
    let mut found = Vec::new();
    for line in &out.raw_in {
        if line.starts_with("notifychannelgrouplist") {
            found.extend(parts_of(line, &["cgid", "name"]));
        }
    }
    if found.is_empty()
        && let Ok(book) = admin.con.get_state()
    {
        for g in book.channel_groups.values() {
            found.push((g.id.0, g.name.clone()));
        }
    }
    Ok(found)
}

/// Parsea las partes de una línea cruda: (valor numérico de keys[0],
/// valor de keys[1]) por parte (des-escapados).
pub(crate) fn parts_of(line: &str, keys: &[&str; 2]) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    let mut cur: Vec<(String, String)> = Vec::new();
    let (_name, parser) = tsproto_packets::commands::CommandParser::new(line.as_bytes());
    let flush = |cur: &mut Vec<(String, String)>, out: &mut Vec<(u64, String)>| {
        if cur.is_empty() {
            return;
        }
        let v1 = cur
            .iter()
            .find(|(k, _)| k == keys[0])
            .and_then(|(_, v)| v.parse().ok());
        let v2 = cur
            .iter()
            .find(|(k, _)| k == keys[1])
            .map(|(_, v)| v.clone());
        if let (Some(id), Some(name)) = (v1, v2) {
            out.push((id, name));
        }
        cur.clear();
    };
    for item in parser {
        match item {
            tsproto_packets::commands::CommandItem::NextCommand => flush(&mut cur, &mut out),
            tsproto_packets::commands::CommandItem::Argument(arg) => {
                if keys.iter().any(|k| arg.name() == k.as_bytes())
                    && let Ok(v) = arg.value().get_str()
                {
                    cur.push((
                        String::from_utf8_lossy(arg.name()).into_owned(),
                        v.into_owned(),
                    ));
                }
            }
        }
    }
    flush(&mut cur, &mut out);
    out
}

/// (cldbid, nickname) de cada parte (`|`) de una línea
/// `notifyclientdbfind`/`notifyclientdblist`: cada parte es una fila.
fn parts_db_rows(line: &str) -> Vec<(u64, String)> {
    let (_name, parser) = tsproto_packets::commands::CommandParser::new(line.as_bytes());
    let mut cur: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();
    let flush = |cur: &mut Vec<(String, String)>, out: &mut Vec<(u64, String)>| {
        let id = cur
            .iter()
            .find(|(k, _)| k == "cldbid")
            .and_then(|(_, v)| v.parse::<u64>().ok());
        let name = cur
            .iter()
            .find(|(k, _)| k == "client_nickname")
            .map(|(_, v)| v.clone());
        if let (Some(id), Some(name)) = (id, name) {
            out.push((id, name));
        }
        cur.clear();
    };
    for item in parser {
        match item {
            tsproto_packets::commands::CommandItem::NextCommand => flush(&mut cur, &mut out),
            tsproto_packets::commands::CommandItem::Argument(arg) => {
                if (arg.name() == b"cldbid" || arg.name() == b"client_nickname")
                    && let Ok(v) = arg.value().get_str()
                {
                    cur.push((
                        String::from_utf8_lossy(arg.name()).into_owned(),
                        v.into_owned(),
                    ));
                }
            }
        }
    }
    flush(&mut cur, &mut out);
    out
}
// ---------- A. Canales ----------

async fn family_channels(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<Option<u64>, String> {
    let fam = "A. Channels";
    // Listado explícito (veredicto + fixture: ¿existe como comando de
    // cliente o solo viene en el burst?).
    let spec = CmdSpec::new("channellist");
    step(
        admin,
        guard,
        run,
        fam,
        "channellist (listado explícito)",
        &spec,
    )
    .await?;
    let before_any = list_channels(admin, guard).await?;

    // A: canal padre con propiedades (nombre, topic, codec, max clients…).
    let spec = CmdSpec::new("channelcreate")
        .arg("cpid", "0")
        .arg("channel_name", format!("{TEST_PREFIX} root"))
        .arg("channel_topic", format!("{TEST_PREFIX} root topic"))
        .arg("channel_codec", "4")
        .arg("channel_codec_quality", "8")
        .arg("channel_maxclients", "24")
        .arg("channel_flag_permanent", "1");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "channelcreate (padre, con propiedades)",
        &spec,
    )
    .await?;
    let after_root = list_channels(admin, guard).await?;
    let root_name = format!("{TEST_PREFIX} root");
    let Some(root_cid) =
        cid_of_created(&out, &root_name).or(resolve_new_id(&out, "cid", &before_any, &after_root)?)
    else {
        note(
            run,
            fam,
            "WARN sin canal raíz",
            "channelcreate falló o no se pudo resolver el cid: se saltan los pasos que \
             necesitan (la limpieza barre igualmente)"
                .into(),
        );
        return Ok(None);
    };
    guard.test_cids.insert(root_cid);
    note(
        run,
        fam,
        "channelcreate → cid",
        format!("cid resuelto: {root_cid}"),
    );

    // A: canal hijo (nace top-level y luego se mueve bajo el padre).
    let spec = CmdSpec::new("channelcreate")
        .arg("cpid", "0")
        .arg("channel_name", format!("{TEST_PREFIX} sub"))
        .arg("channel_topic", format!("{TEST_PREFIX} sub topic"))
        .arg("channel_flag_permanent", "1");
    let out = step(admin, guard, run, fam, "channelcreate (sub, cpid=0)", &spec).await?;
    let after_sub = list_channels(admin, guard).await?;
    let sub_name = format!("{TEST_PREFIX} sub");
    let sub_cid = match cid_of_created(&out, &sub_name).or(resolve_new_id(
        &out,
        "cid",
        &after_root,
        &after_sub,
    )?) {
        Some(cid) => cid,
        None => {
            note(
                run,
                fam,
                "WARN sin sub",
                "no se pudo resolver el cid del sub".into(),
            );
            0
        }
    };
    if sub_cid != 0 {
        guard.test_cids.insert(sub_cid);
    }

    // A: channeledit (topic) sobre el padre.
    let spec = CmdSpec::new("channeledit")
        .arg("cid", root_cid.to_string())
        .arg("channel_topic", format!("{TEST_PREFIX} topic editado"));
    step(admin, guard, run, fam, "channeledit (topic)", &spec).await?;

    // A: channelmove (sub bajo el padre).
    if sub_cid != 0 {
        let spec = CmdSpec::new("channelmove")
            .arg("cid", sub_cid.to_string())
            .arg("cpid", root_cid.to_string());
        step(
            admin,
            guard,
            run,
            fam,
            "channelmove (sub → bajo el padre)",
            &spec,
        )
        .await?;
    }

    // A: permisos de canal (permsid), lectura ±permsid, borrado.
    let spec = CmdSpec::new("channeladdperm")
        .arg("cid", root_cid.to_string())
        .arg("permsid", "i_channel_needed_join_power")
        .arg("permvalue", "10");
    step(admin, guard, run, fam, "channeladdperm (permsid)", &spec).await?;
    let spec = CmdSpec::new("channelpermlist").arg("cid", root_cid.to_string());
    let out = step(
        admin,
        guard,
        run,
        fam,
        "channelpermlist (sin -permsid)",
        &spec,
    )
    .await?;
    let has_permid = out.raw_in.iter().any(|l| l.contains("permid="));
    let spec = CmdSpec::new("channelpermlist")
        .arg("cid", root_cid.to_string())
        .flag("-permsid");
    let out2 = step(admin, guard, run, fam, "channelpermlist -permsid", &spec).await?;
    let has_permsid = out2.raw_in.iter().any(|l| l.contains("permsid="));
    note(
        run,
        fam,
        "channelpermlist formato",
        format!("sin -permsid usa permid={has_permid}; con -permsid usa permsid={has_permsid}"),
    );
    let spec = CmdSpec::new("channeldelperm")
        .arg("cid", root_cid.to_string())
        .arg("permsid", "i_channel_needed_join_power");
    step(admin, guard, run, fam, "channeldelperm (permsid)", &spec).await?;

    // A: grupos de canal (type=1: grupo REGULAR; el 0 es plantilla en
    // TeaSpeak y exige otros permisos).
    let spec = CmdSpec::new("channelgrouplist");
    step(
        admin,
        guard,
        run,
        fam,
        "channelgrouplist (listado explícito)",
        &spec,
    )
    .await?;
    let before_cg = list_channel_groups(admin, guard).await?;
    let spec = CmdSpec::new("channelgroupadd")
        .arg("name", format!("{TEST_PREFIX} cgrp"))
        .arg("type", "1");
    let out = step(admin, guard, run, fam, "channelgroupadd", &spec).await?;
    let after_cg = list_channel_groups(admin, guard).await?;
    let cgid = match resolve_new_id(&out, "cgid", &before_cg, &after_cg)? {
        Some(c) => c,
        None => {
            note(
                run,
                fam,
                "WARN sin grupo de canal",
                "channelgroupadd falló o sin cgid: se saltan los pasos del grupo".into(),
            );
            0
        }
    };
    let own_cldbid = guard.own_cldbid;
    if cgid != 0 {
        guard.test_cgids.insert(cgid);
        let spec = CmdSpec::new("channelgroupaddperm")
            .arg("cgid", cgid.to_string())
            .arg("permsid", "i_channel_needed_join_power")
            .arg("permvalue", "10");
        step(admin, guard, run, fam, "channelgroupaddperm", &spec).await?;
        let spec = CmdSpec::new("channelgrouppermlist").arg("cgid", cgid.to_string());
        step(
            admin,
            guard,
            run,
            fam,
            "channelgrouppermlist (sin -permsid)",
            &spec,
        )
        .await?;
        let spec = CmdSpec::new("channelgrouppermlist")
            .arg("cgid", cgid.to_string())
            .flag("-permsid");
        step(
            admin,
            guard,
            run,
            fam,
            "channelgrouppermlist -permsid",
            &spec,
        )
        .await?;

        let spec = CmdSpec::new("channelgrouprename")
            .arg("cgid", cgid.to_string())
            .arg("name", format!("{TEST_PREFIX} cgrp renamed"));
        step(admin, guard, run, fam, "channelgrouprename", &spec).await?;

        let spec = CmdSpec::new("channelgroupdelperm")
            .arg("cgid", cgid.to_string())
            .arg("permsid", "i_channel_needed_join_power");
        step(admin, guard, run, fam, "channelgroupdelperm", &spec).await?;

        // A: setclientchannelgroup (nuestro cliente en el canal [mcp-test]).
        let spec = CmdSpec::new("setclientchannelgroup")
            .arg("cgid", cgid.to_string())
            .arg("cid", root_cid.to_string())
            .arg("cldbid", own_cldbid.to_string());
        step(
            admin,
            guard,
            run,
            fam,
            "setclientchannelgroup (propio)",
            &spec,
        )
        .await?;
    }

    // A: permisos de cliente-en-canal.
    let spec = CmdSpec::new("channelclientaddperm")
        .arg("cid", root_cid.to_string())
        .arg("cldbid", own_cldbid.to_string())
        .arg("permsid", "i_channel_needed_join_power")
        .arg("permvalue", "10");
    step(admin, guard, run, fam, "channelclientaddperm", &spec).await?;
    let spec = CmdSpec::new("channelclientpermlist")
        .arg("cid", root_cid.to_string())
        .arg("cldbid", own_cldbid.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "channelclientpermlist (sin -permsid)",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("channelclientpermlist")
        .arg("cid", root_cid.to_string())
        .arg("cldbid", own_cldbid.to_string())
        .flag("-permsid");
    step(
        admin,
        guard,
        run,
        fam,
        "channelclientpermlist -permsid",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("channelclientdelperm")
        .arg("cid", root_cid.to_string())
        .arg("cldbid", own_cldbid.to_string())
        .arg("permsid", "i_channel_needed_join_power");
    step(admin, guard, run, fam, "channelclientdelperm", &spec).await?;

    // A: channeldelete del HIJO primero (force=1; el padre se borra en la
    // limpieza).
    if sub_cid != 0 {
        let spec = CmdSpec::new("channeldelete")
            .arg("cid", sub_cid.to_string())
            .arg("force", "1");
        step(
            admin,
            guard,
            run,
            fam,
            "channeldelete (hijo, force=1)",
            &spec,
        )
        .await?;
        guard.test_cids.remove(&sub_cid);
    }

    Ok(Some(root_cid))
}

// ---------- B. Grupos de servidor ----------

async fn family_server_groups(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<Option<u64>, String> {
    let fam = "B. Server groups";
    let spec = CmdSpec::new("servergrouplist");
    step(
        admin,
        guard,
        run,
        fam,
        "servergrouplist (listado explícito)",
        &spec,
    )
    .await?;
    let before = list_server_groups(admin, guard).await?;

    // type=1: grupo REGULAR (el 0 es plantilla en TeaSpeak).
    let spec = CmdSpec::new("servergroupadd")
        .arg("name", format!("{TEST_PREFIX} grp"))
        .arg("type", "1");
    let out = step(admin, guard, run, fam, "servergroupadd", &spec).await?;
    let after = list_server_groups(admin, guard).await?;
    let Some(sgid) = resolve_new_id(&out, "sgid", &before, &after)? else {
        note(
            run,
            fam,
            "WARN sin grupo",
            "servergroupadd falló o sin sgid: se saltan los pasos del grupo".into(),
        );
        return Ok(None);
    };
    guard.test_sgids.insert(sgid);
    note(
        run,
        fam,
        "servergroupadd → sgid",
        format!("sgid resuelto: {sgid}"),
    );

    let spec = CmdSpec::new("servergrouprename")
        .arg("sgid", sgid.to_string())
        .arg("name", format!("{TEST_PREFIX} grp renamed"));
    step(admin, guard, run, fam, "servergrouprename", &spec).await?;

    // Permlist vacío (baseline) y ±permsid tras el lote.
    let spec = CmdSpec::new("servergrouppermlist").arg("sgid", sgid.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "servergrouppermlist (baseline, sin -permsid)",
        &spec,
    )
    .await?;

    // LOTE: 10 permisos en UN solo comando (bool/int mezclados, incluye
    // los 5 exclusivos de TeaSpeak — la familia H los prueba 1 a 1 luego).
    let mut batch = CmdSpec::new("servergroupaddperm")
        .arg("sgid", sgid.to_string())
        .arg("permsid", TEASPEAK_EXCLUSIVE[0].0)
        .arg("permvalue", TEASPEAK_EXCLUSIVE[0].1)
        .arg("permnegated", "0")
        .arg("permskip", "0");
    let mut all: Vec<(&str, &str)> = TEASPEAK_EXCLUSIVE[1..].to_vec();
    all.extend_from_slice(&BATCH_REGULAR);
    for (sid, val) in all {
        batch = batch.part(vec![
            Arg::Val("permsid", sid.into()),
            Arg::Val("permvalue", val.into()),
            Arg::Val("permnegated", "0".into()),
            Arg::Val("permskip", "0".into()),
        ]);
    }
    step(
        admin,
        guard,
        run,
        fam,
        "servergroupaddperm LOTE (10 permisos, 1 comando)",
        &batch,
    )
    .await?;

    let spec = CmdSpec::new("servergrouppermlist").arg("sgid", sgid.to_string());
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergrouppermlist (tras lote, sin -permsid)",
        &spec,
    )
    .await?;
    let count_permid: usize = out
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifyservergrouppermlist"))
        .map(|l| l.matches("permid=").count())
        .sum();
    let spec = CmdSpec::new("servergrouppermlist")
        .arg("sgid", sgid.to_string())
        .flag("-permsid");
    let out2 = step(
        admin,
        guard,
        run,
        fam,
        "servergrouppermlist -permsid (tras lote)",
        &spec,
    )
    .await?;
    let count_permsid: usize = out2
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifyservergrouppermlist"))
        .map(|l| l.matches("permsid=").count())
        .sum();
    note(
        run,
        fam,
        "lectura del lote",
        format!(
            "permlist permid={count_permid} entradas; -permsid={count_permsid} entradas (10 esperadas)"
        ),
    );

    // Borrado por lote (parts). OJO formato: la PRIMERA parte lleva
    // sgid + el primer permsid (igual que el add: `sgid=X permsid=A|permsid=B…`);
    // si el sgid va solo en su parte, TeaSpeak responde
    // `error id=1542 missing required parameter extra_msg=permid`
    // (evidencia del run previo).
    let mut del = CmdSpec::new("servergroupdelperm")
        .arg("sgid", sgid.to_string())
        .arg("permsid", BATCH_REGULAR[0].0);
    for (sid, _) in BATCH_REGULAR[1..].iter() {
        del = del.part(vec![Arg::Val("permsid", (*sid).into())]);
    }
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergroupdelperm LOTE (5 normales, parts)",
        &del,
    )
    .await?;
    if !out.verdict.is_ok() {
        for (sid, _) in BATCH_REGULAR {
            let spec = CmdSpec::new("servergroupdelperm")
                .arg("sgid", sgid.to_string())
                .arg("permsid", sid);
            step(
                admin,
                guard,
                run,
                fam,
                "servergroupdelperm (uno a uno)",
                &spec,
            )
            .await?;
        }
        note(
            run,
            fam,
            "servergroupdelperm lote",
            "el lote falló; se usó borrado 1 a 1".into(),
        );
    }

    // addclient/delclient sobre nuestro propio cldbid.
    let own = guard.own_cldbid;
    let spec = CmdSpec::new("servergroupaddclient")
        .arg("sgid", sgid.to_string())
        .arg("cldbid", own.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "servergroupaddclient (propio)",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("servergroupsbyclientid").arg("cldbid", own.to_string());
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergroupsbyclientid (verifica pertenencia)",
        &spec,
    )
    .await?;
    let joined = out.raw_in.iter().any(|l| {
        l.starts_with("notifyservergroupsbyclientid") && l.contains(&format!("sgid={sgid}"))
    });
    note(
        run,
        fam,
        "pertenencia",
        format!("servergroupsbyclientid muestra el grupo: {joined}"),
    );
    let spec = CmdSpec::new("servergroupdelclient")
        .arg("sgid", sgid.to_string())
        .arg("cldbid", own.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "servergroupdelclient (propio)",
        &spec,
    )
    .await?;

    // servergroupcopy: copia de [mcp-test] grp → se borra en el acto (este
    // borrado ES el probe de servergroupdelete; el original sobrevive a H).
    let before2 = list_server_groups(admin, guard).await?;
    let spec = CmdSpec::new("servergroupcopy")
        .arg("ssgid", sgid.to_string())
        .arg("tsgid", "0")
        .arg("name", format!("{TEST_PREFIX} grp copy"))
        .arg("type", "1");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergroupcopy (solo [mcp-test])",
        &spec,
    )
    .await?;
    let after2 = list_server_groups(admin, guard).await?;
    if let Some(copy_sgid) = resolve_new_id(&out, "sgid", &before2, &after2)? {
        guard.test_sgids.insert(copy_sgid);
        let spec = CmdSpec::new("servergroupdel")
            .arg("sgid", copy_sgid.to_string())
            .arg("force", "1");
        step(
            admin,
            guard,
            run,
            fam,
            "servergroupdelete (copia, force=1)",
            &spec,
        )
        .await?;
        guard.test_sgids.remove(&copy_sgid);
    } else {
        note(
            run,
            fam,
            "WARN sin copia",
            "servergroupcopy falló o sin sgid de la copia".into(),
        );
    }

    note(
        run,
        fam,
        "borrado del original",
        format!("el grupo {sgid} original se borra en H (B-final)"),
    );
    Ok(Some(sgid))
}

// ---------- C. Permisos de cliente ----------

async fn family_client_perms(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<(), String> {
    let fam = "C. Client perms";
    let own = guard.own_cldbid;

    let spec = CmdSpec::new("clientpermlist").arg("cldbid", own.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "clientpermlist (baseline, sin -permsid)",
        &spec,
    )
    .await?;

    let spec = CmdSpec::new("clientaddperm")
        .arg("cldbid", own.to_string())
        .arg("permsid", "b_channel_create_temporary")
        .arg("permvalue", "1")
        .arg("permskip", "0");
    step(
        admin,
        guard,
        run,
        fam,
        "clientaddperm (propio, permsid)",
        &spec,
    )
    .await?;

    let spec = CmdSpec::new("clientpermlist").arg("cldbid", own.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "clientpermlist (sin -permsid)",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("clientpermlist")
        .arg("cldbid", own.to_string())
        .flag("-permsid");
    step(admin, guard, run, fam, "clientpermlist -permsid", &spec).await?;

    let spec = CmdSpec::new("clientdelperm")
        .arg("cldbid", own.to_string())
        .arg("permsid", "b_channel_create_temporary");
    step(
        admin,
        guard,
        run,
        fam,
        "clientdelperm (propio, permsid)",
        &spec,
    )
    .await?;
    Ok(())
}

// ---------- D. Descubrimiento de permisos ----------

async fn family_permission_catalog(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<(), String> {
    let fam = "D. Permission discovery";

    // permissionlist COMPLETO: cientos de notifies → plazo largo.
    let spec = CmdSpec::new("permissionlist").timeout(LONG_TIMEOUT);
    let out = step(admin, guard, run, fam, "permissionlist (completo)", &spec).await?;
    let capture = super::parse_permissionlist(&out.raw_in);
    note(
        run,
        fam,
        "formato de permissionlist",
        format!(
            "{} comandos notifypermissionlist separados, {} entradas, {} límites group_id_end; \
             permid presente: {}",
            capture.notify_count,
            capture.perms.len(),
            capture.boundaries.len(),
            capture.perms.iter().any(|p| p.id.is_some())
        ),
    );
    run.permissionlist = capture;
    Ok(())
}

/// D2: permget/permfind/permoverview/permidgetbyname (necesitan entidades
/// de A/B, corren después).
async fn family_permission_queries(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
    root_cid: Option<u64>,
) -> Result<(), String> {
    let fam = "D. Permission discovery";
    let own = guard.own_cldbid;

    // permidgetbyname: resolución nombre→id (fallback de permid del códec).
    for perm in [
        "b_channel_create_temporary",
        "b_client_music_create_temporary",
        "b_virtualserver_channelgroup_create",
        "b_client_ignore_antiflood",
    ] {
        let spec = CmdSpec::new("permidgetbyname").arg("permsid", perm);
        step(
            admin,
            guard,
            run,
            fam,
            &format!("permidgetbyname {perm}"),
            &spec,
        )
        .await?;
    }

    // permget (por permsid).
    let spec = CmdSpec::new("permget").arg("permsid", "b_channel_create_temporary");
    step(admin, guard, run, fam, "permget (permsid)", &spec).await?;

    // permfind sobre un permiso recién asignado (familia B).
    let spec = CmdSpec::new("permfind").arg("permsid", "b_channel_create_temporary");
    step(
        admin,
        guard,
        run,
        fam,
        "permfind (permsid, asignado en B)",
        &spec,
    )
    .await?;

    // permoverview: nuestro cliente + canal [mcp-test].
    if let Some(root) = root_cid {
        let spec = CmdSpec::new("permoverview")
            .arg("cid", root.to_string())
            .arg("cldbid", own.to_string())
            .arg("permsid", "b_channel_create_temporary");
        step(admin, guard, run, fam, "permoverview (permsid)", &spec).await?;
    } else {
        note(
            run,
            fam,
            "WARN permoverview saltado",
            "sin canal [mcp-test]".into(),
        );
    }

    // D: límites de clones de TeaSpeak (explican los rechazos 521 de las
    // conexiones invitado — hwid/ip — y la familia K).
    for perm in [
        "i_client_max_clones_uid",
        "i_client_max_clones_ip",
        "i_client_max_clones_hwid",
    ] {
        let spec = CmdSpec::new("permget").arg("permsid", perm);
        step(
            admin,
            guard,
            run,
            fam,
            &format!("permget {perm} (valor propio admin)"),
            &spec,
        )
        .await?;
    }
    let spec = CmdSpec::new("permfind").arg("permsid", "i_client_max_clones_ip");
    step(
        admin,
        guard,
        run,
        fam,
        "permfind i_client_max_clones_ip (quién lo tiene)",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("permfind").arg("permsid", "i_client_max_clones_hwid");
    step(
        admin,
        guard,
        run,
        fam,
        "permfind i_client_max_clones_hwid (quién lo tiene)",
        &spec,
    )
    .await?;
    Ok(())
}

// ---------- E. Tokens ----------

async fn family_tokens(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
    mut throwaway: Option<&mut Session>,
    sgid: Option<u64>,
) -> Result<(), String> {
    let fam = "E. Tokens";
    let Some(sgid) = sgid else {
        note(
            run,
            fam,
            "WARN familia saltada",
            "sin grupo [mcp-test]: no hay tokenid1/action_id1 válido".into(),
        );
        return Ok(());
    };
    let sgid_s = sgid.to_string();

    // privilegekeyadd con sintaxis TS3.
    let spec = CmdSpec::new("privilegekeyadd")
        .arg("tokentype", "0")
        .arg("tokenid1", sgid_s.clone())
        .arg("tokenid2", "0")
        .arg("tokendescription", format!("{TEST_PREFIX} cap-token"));
    let out = step(
        admin,
        guard,
        run,
        fam,
        "privilegekeyadd (sintaxis TS3: tokentype/tokenid1…)",
        &spec,
    )
    .await?;
    let ts3_syntax_ok = out.verdict.is_ok();
    let mut token1 = out.find_arg_anywhere("token").filter(|t| !t.is_empty());

    // tokenadd con sintaxis TeaSpeak (action_type/action_id1…).
    let spec = CmdSpec::new("tokenadd")
        .arg("action_type", "0")
        .arg("action_id1", sgid_s.clone())
        .arg("action_id2", "0")
        .arg("token_description", format!("{TEST_PREFIX} cap-token2"));
    let out = step(
        admin,
        guard,
        run,
        fam,
        "tokenadd (sintaxis TeaSpeak: action_type/action_id1…)",
        &spec,
    )
    .await?;
    let teaspeak_syntax_ok = out.verdict.is_ok();
    let token2 = out.find_arg_anywhere("token").filter(|t| !t.is_empty());

    // Si una sintaxis no funcionó, probamos el cruzado.
    if !ts3_syntax_ok && token1.is_none() {
        let spec = CmdSpec::new("privilegekeyadd")
            .arg("action_type", "0")
            .arg("action_id1", sgid_s.clone())
            .arg("action_id2", "0")
            .arg("token_description", format!("{TEST_PREFIX} cap-token3"));
        let out = step(
            admin,
            guard,
            run,
            fam,
            "privilegekeyadd (sintaxis TeaSpeak)",
            &spec,
        )
        .await?;
        token1 = out.find_arg_anywhere("token").filter(|t| !t.is_empty());
    }
    if !teaspeak_syntax_ok && token2.is_none() {
        let spec = CmdSpec::new("tokenadd")
            .arg("tokentype", "0")
            .arg("tokenid1", sgid_s.clone())
            .arg("tokenid2", "0")
            .arg("tokendescription", format!("{TEST_PREFIX} cap-token4"));
        let out = step(admin, guard, run, fam, "tokenadd (sintaxis TS3)", &spec).await?;
        if let Some(t) = out.find_arg_anywhere("token").filter(|t| !t.is_empty()) {
            guard.test_tokens.insert(t);
        }
    }
    if let Some(t) = &token1 {
        guard.test_tokens.insert(t.clone());
    }
    if let Some(t) = &token2 {
        guard.test_tokens.insert(t.clone());
    }

    note(
        run,
        fam,
        "sintaxis que funciona",
        format!(
            "privilegekeyadd TS3: {ts3_syntax_ok}; tokenadd TeaSpeak: {teaspeak_syntax_ok}; \
             tokens creados: {}",
            guard.test_tokens.len()
        ),
    );

    // Listados (alias + formato -new de TeaSpeak).
    let spec = CmdSpec::new("tokenlist");
    let out = step(admin, guard, run, fam, "tokenlist", &spec).await?;
    let plain_ok = out.verdict.is_ok();
    let spec = CmdSpec::new("privilegekeylist");
    let out = step(admin, guard, run, fam, "privilegekeylist (alias)", &spec).await?;
    let alias_ok = out.verdict.is_ok();
    let spec = CmdSpec::new("tokenlist").flag("-new");
    let out = step(admin, guard, run, fam, "tokenlist -new", &spec).await?;
    let new_ok = out.verdict.is_ok();
    note(
        run,
        fam,
        "listados",
        format!("tokenlist: {plain_ok}; privilegekeylist: {alias_ok}; tokenlist -new: {new_ok}"),
    );

    // Consumo de la key desde el desechable (le añade el grupo [mcp-test]).
    let mut used = false;
    if let (Some(t), Some(tw)) = (&token1, throwaway.as_mut()) {
        let spec = CmdSpec::new("privilegekeyuse").arg("token", t.clone());
        let out = step(
            tw,
            guard,
            run,
            fam,
            "privilegekeyuse (consume la key, desde el desechable)",
            &spec,
        )
        .await?;
        used = out.verdict.is_ok();
    } else if token1.is_some() {
        note(
            run,
            fam,
            "WARN sin consumo",
            "sin desechable conectado: no se consume la key (el borrado no la necesita)".into(),
        );
    }
    note(
        run,
        fam,
        "consumo de la key",
        format!("privilegekeyuse ok: {used}"),
    );

    // Re-uso de la key YA consumida → error 3857 (fixture).
    if let (Some(t), Some(tw)) = (&token1, throwaway.as_mut()) {
        let spec = CmdSpec::new("privilegekeyuse").arg("token", t.clone());
        step(
            tw,
            guard,
            run,
            fam,
            "privilegekeyuse (re-uso: 3857 esperado)",
            &spec,
        )
        .await?;
    }

    // Borrado: privilegekeydelete y tokendelete.
    if let Some(t) = &token1 {
        let spec = CmdSpec::new("privilegekeydelete").arg("token", t.clone());
        step(admin, guard, run, fam, "privilegekeydelete", &spec).await?;
    }
    if let Some(t) = &token2 {
        let spec = CmdSpec::new("tokendelete").arg("token", t.clone());
        step(admin, guard, run, fam, "tokendelete", &spec).await?;
    }

    // Verificación: tokenlist ya no muestra los nuestros.
    let spec = CmdSpec::new("tokenlist");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "tokenlist (verificación tras borrado)",
        &spec,
    )
    .await?;
    let remaining = out
        .raw_in
        .iter()
        .any(|l| l.contains(TEST_PREFIX) && l.starts_with("notifytokenlist"));
    note(
        run,
        fam,
        "verificación",
        format!("quedan tokens [mcp-test]: {remaining}"),
    );
    Ok(())
}

// ---------- F. Clientes DB ----------

async fn family_db_clients(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
    uid: &str,
    uid_prefix: String,
) -> Result<(), String> {
    let fam = "F. DB clients";

    // clientdbfind por NICKNAME (el admin).
    let nickname = format!("{TEST_PREFIX} caps-admin");
    let spec = CmdSpec::new("clientdbfind").arg("pattern", nickname);
    let out = step(
        admin,
        guard,
        run,
        fam,
        "clientdbfind (por nickname del admin)",
        &spec,
    )
    .await?;
    let found_by_name = out.raw_in.iter().any(|l| {
        l.starts_with("notifyclientdbfind") && l.contains(&format!("cldbid={}", guard.own_cldbid))
    });
    note(
        run,
        fam,
        "clientdbfind nickname",
        format!("encontrado: {found_by_name}"),
    );

    // clientdbfind por UID (la línea de comando se redacta a mano: el
    // pattern ES el uid del admin).
    let spec = CmdSpec::new("clientdbfind")
        .arg("pattern", uid.to_string())
        .flag("-uid");
    let out = step_custom_cmd(
        admin,
        guard,
        run,
        fam,
        "clientdbfind (por uid del admin, -uid)",
        &spec,
        "clientdbfind pattern=REDACTED -uid".into(),
    )
    .await?;
    let found_by_uid = out.raw_in.iter().any(|l| {
        l.starts_with("notifyclientdbfind") && l.contains(&format!("cldbid={}", guard.own_cldbid))
    });
    note(
        run,
        fam,
        "clientdbfind uid",
        format!("encontrado: {found_by_uid} (uid {uid_prefix}… redactado en la evidencia)"),
    );

    // clientdbinfo (solo si el server lo declara): nuestro propio cldbid.
    let spec = CmdSpec::new("clientdbinfo").arg("cldbid", guard.own_cldbid.to_string());
    step(admin, guard, run, fam, "clientdbinfo (propio)", &spec).await?;
    Ok(())
}

/// F-final: clientdbdelete del desechable. El cldbid viene del guard si
/// la sesión llegó a vivir; si no, se aprende con clientdbfind por el
/// nickname (la conexión fallida DEJA la fila en la DB del server — y los
/// intentos fallidos de RUNS ANTERIORES con otras identidades dejan filas
/// propias: se borran TODAS las que respondan al nickname).
async fn family_db_delete(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "F. DB clients";
    let nickname = format!("{TEST_PREFIX} throwaway");
    let mut targets: Vec<u64> = guard.disposable_cldbids.iter().copied().collect();
    targets.sort_unstable();
    if targets.is_empty() {
        // ¿Quedó fila de un intento fallido (de este run o de uno previo)?
        let spec = CmdSpec::new("clientdbfind").arg("pattern", nickname);
        let out = step(
            admin,
            guard,
            run,
            fam,
            "clientdbfind (fila del desechable tras intento fallido)",
            &spec,
        )
        .await?;
        // Un notifyclientdbfind puede traer varias filas (`|`).
        let found: Vec<u64> = out
            .raw_in
            .iter()
            .filter(|l| l.starts_with("notifyclientdbfind"))
            .flat_map(|l| parts_db_rows(l))
            .map(|(cldbid, _)| cldbid)
            .collect();
        if found.is_empty() {
            note(
                run,
                fam,
                "clientdbdelete saltado",
                "sin desechable en DB (no conectó ni dejó fila)".into(),
            );
            return Ok(());
        }
        note(
            run,
            fam,
            "cldbid del desechable",
            format!("aprendidos por clientdbfind: {found:?} (conexiones fallidas)"),
        );
        targets = found;
        for c in &targets {
            guard.disposable_cldbids.insert(*c);
        }
    }
    for cldbid in targets {
        let spec = CmdSpec::new("clientdbdelete").arg("cldbid", cldbid.to_string());
        let out = step(
            admin,
            guard,
            run,
            fam,
            &format!("clientdbdelete (desechable cldbid={cldbid})"),
            &spec,
        )
        .await?;
        if out.verdict.is_ok() {
            guard.disposable_cldbids.remove(&cldbid);
            run.cleanup
                .deleted
                .push(format!("clientdb cldbid={cldbid}"));
            note(
                run,
                fam,
                "clientdbdelete",
                format!("cldbid {cldbid} borrado de la DB"),
            );
        }
    }
    Ok(())
}

// ---------- G. serveredit ----------

async fn family_server_edit(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "G. serveredit";
    let book = admin
        .con
        .get_state()
        .map_err(|e| format!("get_state: {e}"))?;
    let name = book.server.name.clone();
    let welcome = book.server.welcome_message.clone();

    // Guard: solo reescribir el MISMO valor actual.
    guard.server_edit_expected = vec![
        ("virtualserver_name".into(), name.clone()),
        ("virtualserver_welcomemessage".into(), welcome.clone()),
    ];

    let spec = CmdSpec::new("serveredit").arg("virtualserver_name", name);
    step(
        admin,
        guard,
        run,
        fam,
        "serveredit virtualserver_name (mismo valor)",
        &spec,
    )
    .await?;

    let spec = CmdSpec::new("serveredit").arg("virtualserver_welcomemessage", welcome);
    step(
        admin,
        guard,
        run,
        fam,
        "serveredit virtualserver_welcomemessage (mismo valor)",
        &spec,
    )
    .await?;
    Ok(())
}

// ---------- H. Permisos exclusivos TeaSpeak ----------

async fn family_exclusive_perms(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
    sgid: Option<u64>,
) -> Result<(), String> {
    let fam = "H. TeaSpeak-exclusive perms";
    let Some(sgid) = sgid else {
        note(
            run,
            fam,
            "WARN familia saltada",
            "sin grupo [mcp-test] donde probar los permisos exclusivos".into(),
        );
        return Ok(());
    };
    let sgid_s = sgid.to_string();

    // Escritura 1 a 1.
    for (sid, val) in TEASPEAK_EXCLUSIVE {
        let spec = CmdSpec::new("servergroupaddperm")
            .arg("sgid", sgid_s.clone())
            .arg("permsid", sid)
            .arg("permvalue", val)
            .arg("permnegated", "0")
            .arg("permskip", "0");
        step(
            admin,
            guard,
            run,
            fam,
            &format!("servergroupaddperm {sid}"),
            &spec,
        )
        .await?;
    }

    // Lectura de vuelta con -permsid (nombres NORMALIZADOS: en modo ts3 el
    // server devuelve 43 permsids con un U+0332 insertado — quirk del
    // permission_mapping; ver redact::normalize_permsid).
    let spec = CmdSpec::new("servergrouppermlist")
        .arg("sgid", sgid_s.clone())
        .flag("-permsid");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergrouppermlist -permsid (lectura de vuelta)",
        &spec,
    )
    .await?;
    let raw_names: Vec<String> = out
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifyservergrouppermlist"))
        .flat_map(|l| l.split('|'))
        .filter_map(|p| {
            p.split_once("permsid=")
                .map(|(_, rest)| rest.split(' ').next().unwrap_or("").to_string())
        })
        .collect();
    let normalized: HashSet<String> = raw_names
        .iter()
        .map(|n| super::redact::normalize_permsid(n))
        .collect();
    let mut readable = Vec::new();
    for (sid, _) in TEASPEAK_EXCLUSIVE {
        let ok = normalized.contains(sid);
        readable.push(format!("{sid}={ok}"));
    }
    note(run, fam, "lectura de los 5 exclusivos", readable.join(", "));

    // Borrado (lote con parts, primer permsid en la primera parte; si
    // falla, 1 a 1).
    let mut del = CmdSpec::new("servergroupdelperm")
        .arg("sgid", sgid_s.clone())
        .arg("permsid", TEASPEAK_EXCLUSIVE[0].0);
    for (sid, _) in TEASPEAK_EXCLUSIVE[1..].iter() {
        del = del.part(vec![Arg::Val("permsid", (*sid).into())]);
    }
    let out = step(
        admin,
        guard,
        run,
        fam,
        "servergroupdelperm LOTE (5 exclusivos)",
        &del,
    )
    .await?;
    if !out.verdict.is_ok() {
        for (sid, _) in TEASPEAK_EXCLUSIVE {
            let spec = CmdSpec::new("servergroupdelperm")
                .arg("sgid", sgid_s.clone())
                .arg("permsid", sid);
            step(
                admin,
                guard,
                run,
                fam,
                &format!("servergroupdelperm {sid}"),
                &spec,
            )
            .await?;
        }
    }

    // ---------- B-final: borrado del grupo original ----------
    let spec = CmdSpec::new("servergroupdel")
        .arg("sgid", sgid_s.clone())
        .arg("force", "1");
    step(
        admin,
        guard,
        run,
        "B. Server groups",
        "servergroupdelete (grupo original, tras H)",
        &spec,
    )
    .await?;
    Ok(())
}

// ---------- I. Pruebas negativas (GUEST) ----------

/// Intenta conectar una sesión invitada. Si el server la rechaza con el
/// admin conectado (error 521 `too many clones already connected`,
/// límite `i_client_max_clones_{hwid,ip}` contando al admin), desconecta
/// el admin y reintenta sola. Devuelve (sesión, admin_desconectado);
/// el CALLER debe desconectar la sesión y, si `admin_desconectado`,
/// reconectar el admin con [`reconnect_admin`].
async fn connect_guest_maybe_alone(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    identity: Identity,
    nickname: &str,
    role: Role,
) -> Result<(Option<Session>, bool), String> {
    let fam = "I. Negative tests (guest)";
    match Session::connect(args, identity.clone(), args.client_mode, nickname, role).await {
        Ok(s) => {
            note(
                run,
                fam,
                "guest conectó con el admin arriba",
                format!("{nickname}: sin rechazo de clones (hwid propio por sesión)"),
            );
            Ok((Some(s), false))
        }
        Err(e) => {
            record_refusal(
                run,
                fam,
                &format!("{nickname}: con el admin conectado"),
                &e,
                vec!["se reintenta con el admin desconectado (límite de clones)".into()],
            );
            // DANZA: el admin se va, el guest entra solo.
            let _ = admin.disconnect().await;
            match Session::connect(args, identity, args.client_mode, nickname, role).await {
                Ok(s) => Ok((Some(s), true)),
                Err(e2) => {
                    record_refusal(
                        run,
                        fam,
                        &format!("{nickname}: incluso sin el admin"),
                        &e2,
                        vec!["el invitado no conecta en ningún caso; se saltan sus pruebas".into()],
                    );
                    // El admin YA está desconectado: el caller SIEMPRE debe
                    // reconectarlo (por eso admin_desconectado=true).
                    Ok((None, true))
                }
            }
        }
    }
}

/// Reconecta la sesión admin de la matriz (tras una «danza») y refresca
/// el clid del guard (cambia en cada conexión; el cldbid no).
async fn reconnect_admin(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let identity = load_or_create_identity(&args.identity)?;
    let nickname = format!("{TEST_PREFIX} caps-admin");
    *admin = Session::connect(args, identity, args.client_mode, &nickname, Role::Admin)
        .await
        .map_err(|e| format!("reconectando el admin: {}", e.display))?;
    let (cldbid, clid, _, _) = admin.own_summary()?;
    if cldbid != guard.own_cldbid {
        return Err(format!(
            "el cldbid del admin cambió al reconectar ({} → {}): fixture reiniciado",
            guard.own_cldbid, cldbid
        ));
    }
    guard.allowed_clids.clear();
    guard.allowed_clids.insert(clid);
    note(
        run,
        "I. Negative tests (guest)",
        "admin reconectado",
        format!("clid nuevo: {clid} (cldbid {cldbid} estable)"),
    );
    Ok(())
}

async fn family_negative(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
    root_cid: Option<u64>,
) -> Result<(), String> {
    let fam = "I. Negative tests (guest)";

    // ---------- (1) guest: identidad temporal, NUNCA la enrolada ----------
    // Identidad temporal: los permisos viajan con la identidad — este
    // invitado no tiene nada.
    let guest_identity = Identity::create();
    let guest_nickname = format!("{TEST_PREFIX} guest-neg");
    let (guest, admin_gone) = connect_guest_maybe_alone(
        args,
        run,
        admin,
        guest_identity,
        &guest_nickname,
        Role::GuestNegative,
    )
    .await?;
    if let Some(mut guest) = guest {
        match guest.own_summary() {
            Ok((cldbid, _clid, g_groups, _)) => {
                guard.disposable_cldbids.insert(cldbid);
                note(
                    run,
                    fam,
                    "sesión guest",
                    format!("cldbid={cldbid} grupos del invitado: {g_groups:?} (sin admin)"),
                );
            }
            Err(e) => note(
                run,
                fam,
                "WARN guest sin resumen",
                format!("own_summary falló: {e} (quirk cliententerview #12)"),
            ),
        }

        // I: channelcreate como guest → 2568 esperado.
        let spec = CmdSpec::new("channelcreate")
            .arg("channel_name", format!("{TEST_PREFIX} neg-test"))
            .arg("channel_flag_temporary", "1");
        let out = step(
            &mut guest,
            guard,
            run,
            fam,
            "guest: channelcreate (2568 esperado)",
            &spec,
        )
        .await?;
        if out.verdict.is_ok() {
            // INESPERADO: el server dejó crear. El cid se resuelve con
            // VERIFICACIÓN de nombre (notifychannelcreated): los args `cid`
            // de notificaciones ajenas de la respuesta apuntan a otros
            // canales (evidencia: cid=4, el canal por defecto).
            let name = format!("{TEST_PREFIX} neg-test");
            if let Some(cid) = cid_of_created(&out, &name) {
                guard.test_cids.insert(cid);
            }
            note(
                run,
                fam,
                "WARN guest pudo crear",
                "el guest CREÓ el canal: la limpieza lo barre por nombre (expectativa \
                 incumplida)"
                    .into(),
            );
        }

        // I: servergroupaddperm sgid=9 como guest → 2568 (escape del guard).
        let spec = CmdSpec::new("servergroupaddperm")
            .arg("sgid", "9")
            .arg("permsid", "b_channel_create_temporary")
            .arg("permvalue", "1")
            .arg("permnegated", "0")
            .arg("permskip", "0");
        step(
            &mut guest,
            guard,
            run,
            fam,
            "guest: servergroupaddperm sgid=9 (2568 esperado)",
            &spec,
        )
        .await?;

        // I: parámetro inválido como guest (orden de checks del server:
        // ¿permisos antes que validez de parámetros?).
        let spec = CmdSpec::new("channelcreate")
            .arg("channel_name", format!("{TEST_PREFIX} badprop"))
            .arg("bogus_property", "1");
        step(
            &mut guest,
            guard,
            run,
            fam,
            "guest: channelcreate con propiedad inventada",
            &spec,
        )
        .await?;

        let _ = guest.disconnect().await;
    } else {
        note(
            run,
            fam,
            "WARN negativas de guest saltadas",
            "el invitado no pudo conectarse (ver rechazos arriba)".into(),
        );
    }

    // Reconectar el admin si la danza lo desconectó.
    if admin_gone {
        reconnect_admin(args, run, admin, guard).await?;
    }

    // ---------- (2) admin: el error de parámetro real ----------
    let spec = CmdSpec::new("channelcreate")
        .arg("channel_name", format!("{TEST_PREFIX} badprop-admin"))
        .arg("bogus_property", "1");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "admin: channelcreate con propiedad inventada",
        &spec,
    )
    .await?;
    if out.verdict.is_ok() {
        // El server IGNORÓ la propiedad inventada y creó el canal: el cid
        // se resuelve con verificación de nombre (ver nota del caso guest).
        let name = format!("{TEST_PREFIX} badprop-admin");
        if let Some(cid) = cid_of_created(&out, &name) {
            guard.test_cids.insert(cid);
            note(
                run,
                fam,
                "WARN propiedad ignorada",
                "el server IGNORÓ la propiedad inventada y creó el canal; se barre luego".into(),
            );
        } else {
            note(
                run,
                fam,
                "WARN propiedad ignorada (cid sin resolver)",
                "el server IGNORÓ la propiedad inventada; la limpieza barre el canal por \
                 nombre"
                    .into(),
            );
        }
    }

    // I: valor inválido (tipos) sobre un canal [mcp-test].
    if let Some(root) = root_cid.or_else(|| guard.test_cids.iter().copied().next()) {
        let spec = CmdSpec::new("channeledit")
            .arg("cid", root.to_string())
            .arg("channel_maxclients", "notanumber");
        step(
            admin,
            guard,
            run,
            fam,
            "admin: channeledit con valor inválido",
            &spec,
        )
        .await?;
    } else {
        note(
            run,
            fam,
            "WARN valor inválido saltado",
            "sin canal [mcp-test] para la prueba de valor inválido".into(),
        );
    }
    Ok(())
}

// ---------- M. Evidencia extra ----------

/// clientinfo (respuesta `notifyclientinfo`, quirk de parseo de 0.3) y
/// `version` (el comando barato del antiflood).
async fn family_misc_evidence(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
) -> Result<(), String> {
    let fam = "M. Extra evidence";
    let (own_cldbid, own_clid, _, _) = admin.own_summary()?;
    let _ = own_cldbid;

    let spec = CmdSpec::new("clientinfo").arg("clid", own_clid.to_string());
    let out = step(
        admin,
        guard,
        run,
        fam,
        "clientinfo (respuesta notifyclientinfo, quirk 0.3)",
        &spec,
    )
    .await?;
    let is_notify = out.raw_in.iter().any(|l| l.starts_with("notifyclientinfo"));
    note(
        run,
        fam,
        "formato de clientinfo",
        format!("respuesta con prefijo notify: {is_notify} (TS3 responde `clientinfo`)"),
    );

    let spec = CmdSpec::new("version");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "version (comando barato para el antiflood)",
        &spec,
    )
    .await?;
    note(
        run,
        fam,
        "formato de version",
        format!(
            "respuesta ok: {} · primera línea: {:?}",
            out.verdict.is_ok(),
            out.raw_in.first().cloned().unwrap_or_default()
        ),
    );
    Ok(())
}

// ---------- L. Suscripciones ----------

async fn family_subscriptions(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &CapsGuard,
    throwaway: &mut Session,
    root_cid: u64,
    tw_clid: u64,
) -> Result<(), String> {
    let fam = "L. Subscriptions";

    // channelsubscribeall tras channellistfinished (el burst ya ocurrió;
    // lo repetimos explícito para capturar la respuesta).
    let spec = CmdSpec::new("channelsubscribeall");
    let out = step(admin, guard, run, fam, "channelsubscribeall", &spec).await?;
    let subscribed_lines = out
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifychannelsubscribed"))
        .count();
    note(
        run,
        fam,
        "respuesta de subscribeall",
        format!("{subscribed_lines} notifychannelsubscribed"),
    );

    // Un cliente entra en un canal suscrito → notificaciones.
    let before = admin.tape_len();
    let spec = CmdSpec::new("clientmove")
        .arg("clid", tw_clid.to_string())
        .arg("cid", root_cid.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "clientmove (desechable → canal [mcp-test])",
        &spec,
    )
    .await?;

    // Drenar un instante en AMBAS conexiones (dejar llegar las notifs).
    let _ = admin.drain_for(std::time::Duration::from_secs(1)).await?;
    let _ = throwaway
        .drain_for(std::time::Duration::from_millis(500))
        .await?;
    let notifications: Vec<String> = admin.tape[before..]
        .iter()
        .filter(|l| l.starts_with("notify"))
        .cloned()
        .collect();
    let has_enter = notifications
        .iter()
        .any(|l| l.starts_with("notifycliententerview"));
    let has_left = notifications
        .iter()
        .any(|l| l.starts_with("notifyclientleftview"));
    let has_moved = notifications
        .iter()
        .any(|l| l.starts_with("notifyclientmoved"));
    note(
        run,
        fam,
        "notificaciones del movimiento",
        format!(
            "{} líneas notify; enterview={has_enter} leftview={has_left} moved={has_moved}",
            notifications.len()
        ),
    );
    // Evidencia cruda de las notificaciones (fixture notifycliententerview,
    // con client_type_exact en modo teaspeak).
    run.push(CmdRecord {
        family: fam,
        label: "(notificaciones tras clientmove)".into(),
        cmd: "(recibidas tras clientmove del desechable)".into(),
        verdict: Verdict::Ok,
        response: notifications.iter().map(|l| redact_line(l)).collect(),
        notes: Vec::new(),
    });

    // Volver al canal por defecto (vaciar el [mcp-test] para el borrado).
    let default_cid = guard.default_cid.ok_or("sin canal por defecto")?;
    let spec = CmdSpec::new("clientmove")
        .arg("clid", tw_clid.to_string())
        .arg("cid", default_cid.to_string());
    step(
        admin,
        guard,
        run,
        fam,
        "clientmove (desechable → default, limpieza)",
        &spec,
    )
    .await?;
    Ok(())
}

// ---------- Limpieza + verificación ----------

/// Barrido de entidades `[mcp-test]`: canales (hijos primero), grupos de
/// servidor, grupos de canal y tokens. La VERIFICACIÓN fresca vive en
/// [`final_verification`] (corre al final del todo, tras J/K).
async fn family_cleanup(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "Cleanup";

    // Movernos nosotros al canal por defecto antes de borrar.
    if let Ok(book) = admin.con.get_state() {
        let own_cid = book
            .clients
            .get(&book.own_client)
            .map(|c| c.channel.0)
            .unwrap_or_else(|| default_channel_of(book));
        if own_cid != 0 && guard.test_cids.contains(&own_cid) {
            let default = guard.default_cid.ok_or("sin default")?;
            let own_clid = book.own_client.0;
            let spec = CmdSpec::new("clientmove")
                .arg("clid", own_clid.to_string())
                .arg("cid", default.to_string());
            let _ = step(
                admin,
                guard,
                run,
                fam,
                "clientmove (admin → default)",
                &spec,
            )
            .await;
        }
    }

    // Barrido de canales [mcp-test], hijos primero (hojas por rondas).
    for _round in 0..8 {
        let channels = list_channels(admin, guard).await?;
        let test: Vec<(u64, String)> = channels
            .into_iter()
            .filter(|(_, name)| name.starts_with(TEST_PREFIX))
            .collect();
        if test.is_empty() {
            break;
        }
        let test_ids: HashSet<u64> = test.iter().map(|(c, _)| *c).collect();
        let parents: Vec<u64> = test
            .iter()
            .map(|(c, _)| channel_parent(admin, *c))
            .collect();
        // Hojas: canales cuyo padre NO es [mcp-test].
        let leaves: Vec<u64> = test
            .iter()
            .zip(&parents)
            .filter(|(_, p)| **p == 0 || !test_ids.contains(p))
            .map(|((c, _), _)| *c)
            .collect();
        let mut deleted_round = 0;
        for cid in leaves {
            // REGISTRAR en el guard ANTES de borrar (disciplina + permiso).
            guard.test_cids.insert(cid);
            let spec = CmdSpec::new("channeldelete")
                .arg("cid", cid.to_string())
                .arg("force", "1");
            let out = step(
                admin,
                guard,
                run,
                "A. Channels",
                "channeldelete (barrido, hijo primero)",
                &spec,
            )
            .await;
            if let Ok(out) = &out
                && out.verdict.is_ok()
            {
                deleted_round += 1;
                guard.test_cids.remove(&cid);
                run.cleanup.deleted.push(format!("channel cid={cid}"));
            }
        }
        if deleted_round == 0 {
            note(
                run,
                fam,
                "WARN canales sin borrar",
                format!("canales [mcp-test] restantes: {test:?}"),
            );
            break;
        }
    }

    // Barrido de grupos de servidor [mcp-test].
    let groups = list_server_groups(admin, guard).await?;
    for (sgid, name) in groups {
        if name.starts_with(TEST_PREFIX) {
            guard.test_sgids.insert(sgid);
            let spec = CmdSpec::new("servergroupdel")
                .arg("sgid", sgid.to_string())
                .arg("force", "1");
            let out = step(
                admin,
                guard,
                run,
                "B. Server groups",
                "servergroupdelete (barrido)",
                &spec,
            )
            .await;
            if let Ok(out) = &out
                && out.verdict.is_ok()
            {
                guard.test_sgids.remove(&sgid);
                run.cleanup
                    .deleted
                    .push(format!("servergroup sgid={sgid} {name:?}"));
            }
        }
    }

    // Barrido de grupos de canal [mcp-test].
    let cgroups = list_channel_groups(admin, guard).await?;
    for (cgid, name) in cgroups {
        if name.starts_with(TEST_PREFIX) {
            guard.test_cgids.insert(cgid);
            let spec = CmdSpec::new("channelgroupdel")
                .arg("cgid", cgid.to_string())
                .arg("force", "1");
            let out = step(
                admin,
                guard,
                run,
                "A. Channels",
                "channelgroupdel (barrido)",
                &spec,
            )
            .await;
            if let Ok(out) = &out
                && out.verdict.is_ok()
            {
                guard.test_cgids.remove(&cgid);
                run.cleanup
                    .deleted
                    .push(format!("channelgroup cgid={cgid} {name:?}"));
            }
        }
    }

    // Barrido de tokens [mcp-test] (por valor en el guard y por la lista).
    let spec = CmdSpec::new("tokenlist");
    if let Ok(out) = admin.send(&spec, guard).await {
        let mut to_delete: Vec<String> = Vec::new();
        for line in &out.raw_in {
            if line.starts_with("notifytokenlist")
                && line.contains(TEST_PREFIX)
                && let Some(t) = arg_of(line, "token")
            {
                to_delete.push(t);
            }
        }
        for t in &to_delete {
            guard.test_tokens.insert(t.clone());
        }
        for t in &to_delete {
            let spec = CmdSpec::new("tokendelete").arg("token", t.clone());
            let out = step(
                admin,
                guard,
                run,
                "E. Tokens",
                "tokendelete (barrido)",
                &spec,
            )
            .await;
            if let Ok(out) = &out
                && out.verdict.is_ok()
            {
                run.cleanup.deleted.push("token [mcp-test]".into());
            }
        }
    }
    Ok(())
}

/// Barrido FINAL de clientes DB `[mcp-test]`: `clientdblist` enumera las
/// filas y se borran TODAS las que lleven el prefijo MENOS la de nuestro
/// admin (la identidad enrolada usa nickname [mcp-test] caps-admin y su
/// fila NUNCA se toca). Corre con reintentos: tras la tormenta de
/// conexiones de K el server puede quedarse sordo unos segundos
/// (evidencia: resend de un clientdbdelete ×32 y reconexión automática).
async fn family_db_sweep(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "Cleanup";
    // Filas [mcp-test]: TODAS las que clientdblist encuentre (incluye
    // restos de runs anteriores, p. ej. throwaways de conexiones fallidas)
    // y las conocidas del guard (guest-neg, flood-guest, ip-*).
    // clientdblist se reintenta: tras la tormenta de conexiones de K el
    // server puede quedarse sordo ~30 s (evidencia 0.4: resend x32).
    let mut rows: Vec<(u64, String)> = Vec::new();
    for attempt in 1..=3 {
        if attempt > 1 {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
        let spec = CmdSpec::new("clientdblist").timeout(std::time::Duration::from_secs(8));
        match admin.send(&spec, guard).await {
            Ok(out) if out.verdict.is_ok() => {
                rows = out
                    .raw_in
                    .iter()
                    .filter(|l| l.starts_with("notifyclientdblist"))
                    .flat_map(|l| parts_db_rows(l))
                    .filter(|(cldbid, name)| {
                        name.starts_with(TEST_PREFIX)
                            && *cldbid != guard.own_cldbid
                            && !guard.disposable_cldbids.contains(cldbid)
                    })
                    .collect();
                note(
                    run,
                    fam,
                    "clientdblist (barrido DB)",
                    format!(
                        "{} filas [mcp-test] además de las conocidas: {:?}",
                        rows.len(),
                        rows.iter()
                            .map(|(c, n)| format!("{c} {n:?}"))
                            .collect::<Vec<_>>()
                    ),
                );
                break;
            }
            Ok(out) => note(
                run,
                fam,
                &format!("WARN clientdblist intento {attempt}"),
                format!(
                    "veredicto {}: {}",
                    out.verdict.label(),
                    if attempt < 3 {
                        "se reintenta"
                    } else {
                        "el barrido usa solo los cldbid conocidos"
                    }
                ),
            ),
            Err(e) => note(
                run,
                fam,
                &format!("WARN clientdblist intento {attempt} falló"),
                format!(
                    "{e}; {}",
                    if attempt < 3 {
                        "se reintenta"
                    } else {
                        "el barrido usa solo los cldbid conocidos"
                    }
                ),
            ),
        }
    }
    for c in guard
        .disposable_cldbids
        .iter()
        .filter(|c| **c != guard.own_cldbid)
    {
        rows.push((*c, String::new()));
    }
    rows.sort_unstable();
    rows.dedup_by_key(|(c, _)| *c);
    for (cldbid, _name) in rows {
        guard.disposable_cldbids.insert(cldbid);
        // Reintentos: el server puede tardar en responder tras la fase K.
        let mut deleted = false;
        for attempt in 1..=3 {
            if attempt > 1 {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            }
            let spec = CmdSpec::new("clientdbdelete").arg("cldbid", cldbid.to_string());
            let out = step(
                admin,
                guard,
                run,
                fam,
                &format!("clientdbdelete (barrido cldbid={cldbid}, intento {attempt})"),
                &spec,
            )
            .await;
            if let Ok(out) = out
                && out.verdict.is_ok()
            {
                deleted = true;
                break;
            }
        }
        if deleted {
            guard.disposable_cldbids.remove(&cldbid);
            run.cleanup
                .deleted
                .push(format!("clientdb cldbid={cldbid}"));
        } else {
            note(
                run,
                fam,
                "WARN fila DB sin borrar",
                format!("cldbid={cldbid}: clientdbdelete falló tras 3 intentos"),
            );
        }
    }
    Ok(())
}

/// VERIFICACIÓN FINAL: listados FRESCOS (cero `[mcp-test]` en
/// channellist/servergrouplist/channelgrouplist/tokenlist) + clientdblist
/// (cero filas de cliente DB `[mcp-test]` salvo la del propio admin).
/// NOTA: clientdbfind NO sirve para escanear por prefijo: su pattern es
/// coincidencia EXACTA de nickname (pattern=[mcp-test] → 1281 aunque haya
/// filas [mcp-test] xxx; evidencia 0.4).
async fn final_verification(
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "Cleanup";
    let scans: Vec<(&str, Vec<(u64, String)>)> = vec![
        ("channellist", list_channels(admin, guard).await?),
        ("servergrouplist", list_server_groups(admin, guard).await?),
        ("channelgrouplist", list_channel_groups(admin, guard).await?),
    ];
    let mut clean = true;
    for (what, items) in scans {
        let leftovers: Vec<String> = items
            .iter()
            .filter(|(_, name)| name.starts_with(TEST_PREFIX))
            .map(|(id, name)| format!("{what}: {name} (id={id})"))
            .collect();
        if !leftovers.is_empty() {
            clean = false;
        }
        run.cleanup.final_scans.push((what.into(), leftovers));
    }
    // tokenlist final.
    let spec = CmdSpec::new("tokenlist");
    if let Ok(out) = admin.send(&spec, guard).await {
        let leftovers: Vec<String> = out
            .raw_in
            .iter()
            .filter(|l| l.starts_with("notifytokenlist") && l.contains(TEST_PREFIX))
            .map(|l| redact_line(l))
            .collect();
        if !leftovers.is_empty() {
            clean = false;
        }
        run.cleanup
            .final_scans
            .push(("tokenlist".into(), leftovers));
    }
    // clientdblist final: filas [mcp-test] (la del admin no cuenta).
    let spec = CmdSpec::new("clientdblist");
    let db_leftovers: Vec<String> = match admin.send(&spec, guard).await {
        Ok(out) => out
            .raw_in
            .iter()
            .filter(|l| l.starts_with("notifyclientdblist"))
            .flat_map(|l| parts_db_rows(l))
            .filter(|(cldbid, name)| name.starts_with(TEST_PREFIX) && *cldbid != guard.own_cldbid)
            .map(|(cldbid, name)| format!("clientdblist: {name} (cldbid={cldbid})"))
            .collect(),
        Err(e) => {
            clean = false;
            vec![format!("no se pudo listar: {e}")]
        }
    };
    if !db_leftovers.is_empty() {
        clean = false;
    }
    run.cleanup
        .final_scans
        .push(("clientdblist [mcp-test]".into(), db_leftovers));
    run.cleanup.clean = clean;
    note(
        run,
        fam,
        "verificación final",
        format!(
            "cero [mcp-test] en los 4 listados + clientdblist: {clean} (borrados: {} entidades)",
            run.cleanup.deleted.len()
        ),
    );
    Ok(())
}

fn default_channel_of(book: &tsclientlib::data::Connection) -> u64 {
    book.channels
        .values()
        .find(|c| c.is_default.unwrap_or(false))
        .map(|c| c.id.0)
        .unwrap_or(0)
}

pub(crate) fn channel_parent(admin: &Session, cid: u64) -> u64 {
    admin
        .con
        .get_state()
        .ok()
        .and_then(|b| b.channels.get(&tsclientlib::ChannelId(cid)))
        .map(|c| c.parent.0)
        .unwrap_or(0)
}

// ---------- J. Antiflood ----------

async fn family_antiflood(
    args: &Args,
    run: &mut CapsRun,
    admin: &mut Session,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "J. Antiflood";

    // Ajustes antiflood del virtualserver: serverinfo es UNSUPPORTED en el
    // protocolo de cliente de TeaSpeak 1.5.6 (error 256; evidencia), así
    // que los ajustes no se pueden leer por este camino — se registra el
    // veredicto y la medición empírica (ramp) manda.
    let spec = CmdSpec::new("serverinfo");
    let out = step(
        admin,
        guard,
        run,
        fam,
        "serverinfo (ajustes antiflood)",
        &spec,
    )
    .await?;
    let mut settings = Vec::new();
    for line in &out.raw_in {
        for key in [
            "virtualserver_antiflood_points_tick_reduce",
            "virtualserver_antiflood_points_needed_command_block",
            "virtualserver_antiflood_points_needed_ip_block",
        ] {
            if let Some(v) = arg_of(line, key) {
                settings.push((key.to_string(), v));
            }
        }
    }
    if settings.is_empty() {
        note(
            run,
            fam,
            "ajustes antiflood ilegibles",
            "serverinfo no está en el protocolo de cliente (256) y no hay alternativa: la \
             medición del ramp es la fuente"
                .into(),
        );
    }

    // ¿El Server Admin ignora el antiflood? (lectura de sgid 9).
    let spec = CmdSpec::new("servergrouppermlist")
        .arg("sgid", "9")
        .flag("-permsid");
    if let Ok(out) = admin.send(&spec, guard).await {
        let ignores = out
            .raw_in
            .iter()
            .any(|l| l.contains("b_client_ignore_antiflood"));
        note(
            run,
            fam,
            "Server Admin",
            format!("b_client_ignore_antiflood presente en sgid 9: {ignores}"),
        );
    }

    // Comando barato: version (con fallback a servergrouplist si el server
    // no lo acepta en el protocolo de cliente).
    let mut flood_cmd = "version";
    let spec = CmdSpec::new("version");
    if let Ok(out) = admin.send(&spec, guard).await
        && !out.verdict.is_ok()
    {
        flood_cmd = "servergrouplist";
        note(
            run,
            fam,
            "comando del ramp",
            "version no aceptado → el ramp usa servergrouplist".into(),
        );
    }

    // Sesión admin FRESCA para el ramp (puntos antiflood a cero): si el
    // server la rechaza (límite de clones con la de la matriz), el ramp
    // corre sobre la propia sesión de la matriz.
    let flood_admin = Session::connect(
        args,
        load_or_create_identity(&args.identity)?,
        args.client_mode,
        &format!("{TEST_PREFIX} flood-admin"),
        Role::Admin,
    )
    .await;
    let matrix_admin_ramped;
    let report = match flood_admin {
        Ok(mut s) => {
            matrix_admin_ramped = false;
            let r = ramp_flood(&mut s, guard, flood_cmd, "admin").await?;
            let _ = s.disconnect().await;
            r
        }
        Err(e) => {
            matrix_admin_ramped = true;
            record_refusal(
                run,
                fam,
                "flood-admin: sesión fresca rechazada",
                &e,
                vec!["el ramp corre sobre la sesión admin de la matriz".into()],
            );
            ramp_flood(admin, guard, flood_cmd, "admin").await?
        }
    };

    // Fallback: si el admin no disparó nada (p. ej. SA ignora el
    // antiflood), probamos como GUEST: los defaults del rate limiter de
    // 1.3 los necesita el proyecto.
    let mut admin_gone = false;
    if report.first_error.is_none() {
        let guest_identity = Identity::create();
        let (guest, gone) = connect_guest_maybe_alone(
            args,
            run,
            admin,
            guest_identity,
            &format!("{TEST_PREFIX} flood-guest"),
            Role::GuestFlood,
        )
        .await?;
        admin_gone = gone;
        if let Some(mut guest) = guest {
            if let Ok((cldbid, _, _, _)) = guest.own_summary() {
                guard.disposable_cldbids.insert(cldbid);
            }
            let guest_report = ramp_flood(&mut guest, guard, flood_cmd, "guest").await?;
            let _ = guest.disconnect().await;
            if guest_report.first_error.is_some() {
                run.antiflood = Some(guest_report);
            } else {
                run.antiflood = Some(report);
            }
        } else {
            run.antiflood = Some(report);
        }
    } else {
        run.antiflood = Some(report);
    }

    // Si la danza del guest desconectó el admin de la matriz (o el ramp
    // sobre él lo dejó inservible), reconectarlo: K/limpieza final lo
    // necesitan.
    let admin_touched = admin_gone
        || (matrix_admin_ramped
            && run
                .antiflood
                .as_ref()
                .is_some_and(|r| r.role == "admin" && r.recovered == Some(false)));
    if admin_touched {
        note(
            run,
            fam,
            "WARN admin de la matriz tocado",
            "se reconecta para K/limpieza final".into(),
        );
        reconnect_admin(args, run, admin, guard).await?;
    }

    if let Some(r) = &run.antiflood {
        println!(
            "== antiflood ({}): rate alcanzada {} cmd/s, {} comandos, primer error: {}, \
             conexión muerta: {}, recuperada: {:?} ==",
            r.role,
            r.rate_reached,
            r.commands_sent,
            r.first_error
                .as_ref()
                .map(|v| v.label())
                .unwrap_or_else(|| "ninguno".into()),
            r.connection_killed,
            r.recovered
        );
    }
    note(
        run,
        fam,
        "sesión del ramp admin",
        if matrix_admin_ramped {
            "caps-admin (sesión de la matriz, sesión fresca rechazada)".into()
        } else {
            "flood-admin (sesión fresca)".into()
        },
    );
    Ok(())
}

/// Ramp de antiflood sobre una sesión: fases de tasa creciente, envío
/// pipelined (sin esperar respuesta), parada al primer error.
async fn ramp_flood(
    session: &mut Session,
    guard: &CapsGuard,
    cmd: &str,
    role: &str,
) -> Result<AntifloodReport, String> {
    let mut report = AntifloodReport {
        role: role.into(),
        ..Default::default()
    };
    let mut total_sent = 0usize;
    'phases: for rate in FLOOD_RATES {
        let interval = std::time::Duration::from_secs_f64(1.0 / rate);
        let phase_deadline =
            tokio::time::Instant::now() + std::time::Duration::from_secs_f64(FLOOD_PHASE_SECS);
        let mut sent_phase = 0usize;
        while tokio::time::Instant::now() < phase_deadline && total_sent < FLOOD_MAX_COMMANDS {
            let tape_pos = session.tape_len();
            let spec = CmdSpec::new(cmd);
            session.fire(&spec, guard)?;
            sent_phase += 1;
            total_sent += 1;
            // Drenar hasta el siguiente tick: contamos respuestas y
            // buscamos el primer error o caída de la conexión.
            let (_oks, first_err, closed) = session.drain_for(interval).await?;
            if let Some((_, verdict)) = first_err {
                report.rate_reached = rate;
                report.commands_sent = total_sent;
                report.first_error = Some(verdict);
                report.error_line = session
                    .first_error_line_after(tape_pos)
                    .map(|l| redact_line(&l));
                report.connection_killed = closed;
                report.phases.push((rate, sent_phase));
                break 'phases;
            }
            if closed {
                // La conexión murió sin error de comando: el server la tiró.
                report.rate_reached = rate;
                report.commands_sent = total_sent;
                report.connection_killed = true;
                report.error_line = session
                    .first_error_line_after(tape_pos)
                    .map(|l| redact_line(&l));
                report.phases.push((rate, sent_phase));
                break 'phases;
            }
        }
        report.phases.push((rate, sent_phase));
        if total_sent >= FLOOD_MAX_COMMANDS {
            break;
        }
        eprintln!("[caps] antiflood({role}): fase {rate} cmd/s OK ({sent_phase} comandos)");
    }
    report.commands_sent = total_sent;
    if report.first_error.is_none() {
        report.rate_reached = FLOOD_RATES[FLOOD_RATES.len() - 1];
    }

    // Recuperación: esperar y volver a preguntar (la conexión muerta
    // intenta reconectar sola la librería).
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    let spec = CmdSpec::new(cmd);
    report.recovered = Some(match session.send(&spec, guard).await {
        Ok(out) => out.verdict.is_ok(),
        Err(_) => false,
    });
    Ok(report)
}

// ---------- K. Límite de conexiones por IP ----------

async fn family_ip_limit(
    args: &Args,
    run: &mut CapsRun,
    guard: &mut CapsGuard,
) -> Result<(), String> {
    let fam = "K. IP limit";
    let identity = load_or_create_identity(&args.identity)?;
    let mut report = IpLimitReport::default();
    let mut sessions: Vec<Session> = Vec::new();
    // NOTA: la sesión admin de la matriz sigue conectada (y ya sabemos
    // por la fase J si el límite de clones la cuenta); cada conexión aquí
    // usa la MISMA identidad admin y un hwid PROPIO (ver hwid_for), así
    // que la medición aísla i_client_max_clones_{ip,uid} +
    // voice.client_connect_limit.
    report
        .notes
        .push("conexiones previas desde la IP al empezar: 1 (caps-admin; las sesiones de J ya están cerradas)".into());

    // Fase secuencial: hasta 8 (matriz), uno tras otro, misma identidad.
    let sequential_max = 8;
    for i in 0..sequential_max {
        let nickname = format!("{TEST_PREFIX} ip-{i}");
        match Session::connect(
            args,
            identity.clone(),
            args.client_mode,
            &nickname,
            Role::GuestIpLimit,
        )
        .await
        {
            Ok(s) => {
                if let Ok((cldbid, _, _, _)) = s.own_summary() {
                    guard.disposable_cldbids.insert(cldbid);
                }
                sessions.push(s);
                report.sequential_ok += 1;
                report.sequential_tries = i + 1;
            }
            Err(e) => {
                report.sequential_tries = i + 1;
                record_refusal(
                    run,
                    fam,
                    &format!("conexión secuencial #{i} rechazada"),
                    &e,
                    Vec::new(),
                );
                if let Some((id, msg, line)) = e.refusal {
                    report.rejection = Some((id, msg, line));
                } else {
                    report
                        .notes
                        .push(format!("rechazo sin error: {}", e.display));
                }
                break;
            }
        }
    }

    // Fase burst (solo si nadie fue rechazado): 6 más, CONCURRENTES, para
    // superar voice.client_connect_limit=10 intentos/s por IP.
    if report.rejection.is_none() && report.sequential_ok == sequential_max {
        let burst = 6;
        let futs: Vec<_> = (0..burst)
            .map(|i| {
                let nickname = format!("{TEST_PREFIX} ip-b-{i}");
                let identity = identity.clone();
                async move {
                    (
                        nickname,
                        Session::connect(
                            args,
                            identity,
                            args.client_mode,
                            &format!("{TEST_PREFIX} ip-b-{i}"),
                            Role::GuestIpLimit,
                        )
                        .await,
                    )
                }
            })
            .collect();
        let results = join_all(futs).await;
        report.burst_tries = burst;
        for (nickname, res) in results {
            match res {
                Ok(s) => {
                    if let Ok((cldbid, _, _, _)) = s.own_summary() {
                        guard.disposable_cldbids.insert(cldbid);
                    }
                    note(
                        run,
                        fam,
                        &format!("burst {nickname}"),
                        "conexión abierta".into(),
                    );
                    sessions.push(s);
                    report.burst_ok += 1;
                }
                Err(e) => {
                    record_refusal(
                        run,
                        fam,
                        &format!("burst {nickname} rechazada"),
                        &e,
                        Vec::new(),
                    );
                    match &e.refusal {
                        Some((id, msg, line)) => {
                            if report.rejection.is_none() {
                                report.rejection = Some((*id, msg.clone(), line.clone()));
                            }
                        }
                        None => report.notes.push(format!(
                            "burst {nickname}: rechazo sin error: {}",
                            e.display
                        )),
                    }
                }
            }
        }
    }

    report.notes.push(
        "config del fixture: voice.client_connect_limit=10 (intentos de conexión/s por IP; \
         docker/teaspeak/NOTES.md); i_client_max_clones_{ip,uid} del admin decide el \
         límite real de simultáneas (ver D2)"
            .into(),
    );

    // Cierre limpio de todas.
    for mut s in sessions {
        let _ = s.disconnect().await;
    }

    // ---------- K2: ventana del límite de clones (error 521) ----------
    // Evidencia previa (throwaway/guest-neg): una conexión invitado es
    // rechazada con 521 `too many clones already connected (ip)` si otra
    // conexión de la MISMA IP se unió hace pocos segundos, y es ACEPTADA
    // cuando esa conexión lleva ~36 s o se ha desconectado. Medimos la
    // ventana: probe admin (nunca rechazado) en t=0 e intentos de guest a
    // intervalos crecientes; al final, desconectamos el probe y probamos
    // inmediato (desconectar libera el hueco).
    // Pausa de asentamiento: las conexiones de K acaban de cerrarse.
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    let identity = load_or_create_identity(&args.identity)?;
    let probe = Session::connect(
        args,
        identity,
        args.client_mode,
        &format!("{TEST_PREFIX} clone-probe"),
        Role::Admin,
    )
    .await;
    if let Ok(mut probe) = probe {
        let guest_identity = Identity::create();
        let guest_name = format!("{TEST_PREFIX} clone-guest");
        let mut connected: Option<Session> = None;
        let delays_s = [1u64, 5, 5, 10, 10, 10];
        let mut elapsed = 0u64;
        for (i, delay) in delays_s.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(std::time::Duration::from_secs(*delay)).await;
            }
            elapsed += *delay;
            let attempt = Session::connect(
                args,
                guest_identity.clone(),
                args.client_mode,
                &guest_name,
                Role::GuestIpLimit,
            )
            .await;
            match attempt {
                Ok(s) => {
                    record_k_clone(run, &format!("guest a +{elapsed}s del probe: ACEPTADO"));
                    connected = Some(s);
                    break;
                }
                Err(e) => {
                    record_k_clone_refusal(run, elapsed, &e);
                }
            }
        }
        // El guest conectado se desconecta PRIMERO (si quedara viva, su
        // propia conexión contaría para el siguiente intento).
        if let Some(mut s) = connected.take() {
            if let Ok((cldbid, _, _, _)) = s.own_summary() {
                guard.disposable_cldbids.insert(cldbid);
            }
            let _ = s.disconnect().await;
        }
        let _ = probe.disconnect().await;
        // Con TODO desconectado, el guest debe entrar INMEDIATO: una
        // conexión desconectada deja de contar al instante (evidencia de
        // la «danza» de la familia I: guest aceptado 45 ms después de
        // desconectar al admin).
        match Session::connect(
            args,
            guest_identity,
            args.client_mode,
            &guest_name,
            Role::GuestIpLimit,
        )
        .await
        {
            Ok(mut s) => {
                record_k_clone(run, "guest inmediato con todo desconectado: ACEPTADO");
                if let Ok((cldbid, _, _, _)) = s.own_summary() {
                    guard.disposable_cldbids.insert(cldbid);
                }
                let _ = s.disconnect().await;
            }
            Err(e) => record_k_clone_refusal(run, 0, &e),
        }
    } else {
        note(
            run,
            fam,
            "WARN ventana de clones no medida",
            "el probe admin no conectó".into(),
        );
    }

    note(
        run,
        fam,
        "resultado",
        format!(
            "secuencial: {}/{} abiertas; burst: {}/{}; rechazo: {}",
            report.sequential_ok,
            report.sequential_tries,
            report.burst_ok,
            report.burst_tries,
            report
                .rejection
                .as_ref()
                .map(|(id, msg, _)| format!("id={id} msg={msg:?}"))
                .unwrap_or_else(|| "ninguno".into())
        ),
    );
    run.ip_limit = Some(report);
    Ok(())
}

/// Registro compacto de un resultado de la ventana de clones (K2).
fn record_k_clone(run: &mut CapsRun, label: &str) {
    note(
        run,
        "K. IP limit",
        label,
        "el guest entró: la conexión co-IP ya no cuenta para el límite de clones".into(),
    );
}

fn record_k_clone_refusal(run: &mut CapsRun, elapsed: u64, e: &super::session::ConnectFailure) {
    record_refusal(
        run,
        "K. IP limit",
        &format!("guest a +{elapsed}s del probe: RECHAZADO"),
        e,
        vec!["límite de clones por IP (i_client_max_clones_ip, ventana temporal)".into()],
    );
}

// ---------- resolución de ids ----------

/// cid de un canal recién CREADO: se lee del `notifychannelcreated` de la
/// respuesta VERIFICANDO el nombre (la respuesta lleva además
/// notificaciones ajenas con args `cid=`, p. ej. `notifychannelsubscribed
/// es=0 cid=4` del canal por defecto — buscar `cid` a ciegas resuelve mal:
/// evidencia 0.4, canal equivocado cid=4).
pub(crate) fn cid_of_created(out: &CmdOutcome, name: &str) -> Option<u64> {
    out.raw_in
        .iter()
        .filter(|l| l.starts_with("notifychannelcreated"))
        .find_map(|l| {
            let cid = arg_of(l, "cid")?.parse().ok()?;
            let n = arg_of(l, "channel_name")?;
            (n == name).then_some(cid)
        })
}

/// Nuevo id tras un create: primero el DIFF de listados con verificación
/// del prefijo `[mcp-test]` (la respuesta puede contener notificaciones
/// ajenas con el mismo nombre de arg), luego el argumento de la respuesta
/// como último recurso.
pub(crate) fn resolve_new_id(
    out: &CmdOutcome,
    key: &str,
    before: &[(u64, String)],
    after: &[(u64, String)],
) -> Result<Option<u64>, String> {
    // 1) Diff de listados (el nuevo id debe ser una entidad [mcp-test]).
    let before_ids: HashSet<u64> = before.iter().map(|(id, _)| *id).collect();
    let mut new_ids: Vec<u64> = after
        .iter()
        .map(|(id, name)| (id, name))
        .filter(|(id, name)| !before_ids.contains(id) && name.starts_with(TEST_PREFIX))
        .map(|(id, _)| *id)
        .collect();
    new_ids.sort_unstable();
    if let Some(id) = new_ids.first() {
        return Ok(Some(*id));
    }
    // 2) De la respuesta (último recurso: args de notificaciones ajenas).
    if let Some(v) = out.find_arg_anywhere(key)
        && let Ok(id) = v.parse::<u64>()
    {
        return Ok(Some(id));
    }
    Ok(None)
}
