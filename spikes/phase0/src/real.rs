//! Tareas 0.3R y 0.4R del plan: enrolamiento y comparación contra el
//! servidor REAL del usuario (perfil `principal`).
//!
//! * `--mode real-enroll` (0.3R): identidad FRESCA (nunca la del fixture
//!   local, guardada en `./.data/phase0/real_identity.txt`, 0600),
//!   conexión como GUEST probando `teaspeak` y luego `ts3` si falla,
//!   grupos ANTES (`servergroupsbyclientid`, con fallback al Book porque
//!   como guest puede devolver `error id=1281 sql empty result set`),
//!   consumo de la privilege key del ENTORNO
//!   (`BOT_EDICION_PRIVILEGE_KEY`: jamás se loguea — el fork redacta
//!   `token=` en el log de comandos, parche 0006, y este módulo redacta
//!   la cinta antes de imprimir/persistir), grupos DESPUÉS, desconexión
//!   limpia, RE-conexión (persistencia) y
//!   `./.data/phase0/real_enrollment.json`. La key es de UN solo uso: si
//!   el server la rechaza, el run PARA sin intentar ninguna escritura ni
//!   comando alternativo.
//! * `--mode real-caps` (0.4R): `permissionlist` en vivo en AMBOS modos de
//!   cliente (`data/live/permissionlist_<ver>_<modo>.json`, misma forma
//!   que las capturas locales), comparación contra el local 1.5.6 con
//!   nombres NORMALIZADOS (U+0332 del modo ts3) que se APPENDIXA a
//!   `docs/mode-comparison.md` como «## Servidor real», y un smoke de
//!   escritura MÍNIMO con el guard de caps activo (toda entidad creada
//!   se llama `[mcp-test] …`): servergroupadd con lote de 4 permisos y
//!   read-back, channelcreate padre/hijo con permiso y read-back,
//!   borrado con hijo primero. Al final: barrido de restos, escaneos
//!   FRESCOS de cero `[mcp-test]` y reconexión final que demuestra que
//!   el enrolamiento sigue vivo.
//!
//! Reutiliza la sesión de caps (cinta cruda + veredictos construidos
//! desde la línea `error` cruda, por si el real devuelve un id de error
//! que el enum del fork aún no conoce) y su [`CapsGuard`]: el rol
//! `RealEnroll` añade la única excepción de token del spike.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant};

use tsclientlib::Identity;

use crate::caps::guard::CapsGuard;
use crate::caps::json::Json as J;
use crate::caps::matrix::{
    channel_parent, list_channel_groups, list_channels, list_server_groups, parts_of,
    resolve_new_id,
};
use crate::caps::redact::{normalize_permsid, redact_line};
use crate::caps::report;
use crate::caps::session::{Arg, CmdSpec, ConnectFailure, Role, Session};
use crate::caps::{CmdRecord, PermissionListCapture, TEST_PREFIX, Verdict, parse_permissionlist};
use crate::{Args, ClientMode, load_or_create_identity, save_identity};

/// Identidad del EDITOR real (permanente tras 0.3R; D7). NUNCA la del
/// fixture local.
const REAL_IDENTITY: &str = "./.data/phase0/real_identity.txt";
/// Resultado estructurado del enrolamiento real (0.3R).
const REAL_ENROLLMENT_JSON: &str = "./.data/phase0/real_enrollment.json";
/// Evidencia estructurada de 0.4R (smoke + limpieza).
const REAL_CAPS_JSON: &str = "./.data/phase0/real_caps.json";
/// Doc con la sección «## Servidor real».
const MODE_COMPARISON_DOC: &str = "docs/mode-comparison.md";
/// Capturas locales del fixture para comparar.
const LOCAL_LIST_DIR: &str = "data/live";

/// Pausa entre comandos del smoke: el fixture local ignora el antiflood
/// del SA, pero el servidor real NO se conoce (riesgo 6): en serie y con
/// margen.
const SMOKE_PAUSE: Duration = Duration::from_millis(300);
/// Reintentos de las RE-conexiones (el real puede contar clones por IP
/// durante una ventana de ~30 s: evidencia K2 local; desconectar libera
/// al instante, así que reintentar con pausa basta).
const RECONNECT_TRIES: u8 = 3;
const RECONNECT_PAUSE: Duration = Duration::from_secs(8);
/// Reintentos de la re-consulta de grupos tras consumir la key
/// (la asignación puede tardar un instante en verse).
const GROUP_QUERY_TRIES: usize = 5;
/// Los 5 permisos exclusivos de TeaSpeak (matriz H local): el lote del
/// smoke usa el primero que exista en el permissionlist REAL.
const TEASPEAK_EXCLUSIVE: [&str; 5] = [
    "b_client_music_create_temporary",
    "b_playlist_create",
    "b_video_screen",
    "i_client_max_channels",
    "b_client_query_create",
];

// ---------- entorno ----------

/// Coordenadas del servidor real (`.env` → env del contenedor dev).
struct RealTarget {
    host: String,
    port: u16,
}

fn read_real_target() -> Result<RealTarget, String> {
    let host = std::env::var("BOT_EDICION_REAL_HOST")
        .map_err(|_| "falta BOT_EDICION_REAL_HOST en el entorno (ven .env)".to_string())?;
    let host = host.trim().to_string();
    if host.is_empty() {
        return Err("BOT_EDICION_REAL_HOST está vacío".into());
    }
    let port = std::env::var("BOT_EDICION_REAL_PORT")
        .map_err(|_| "falta BOT_EDICION_REAL_PORT en el entorno".to_string())?;
    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| format!("BOT_EDICION_REAL_PORT inválido: {port:?}"))?;
    Ok(RealTarget { host, port })
}

/// La privilege key real: se lee AQUÍ, solo para enviarla. El valor jamás
/// llega a un log, un error o un archivo (solo su longitud, como 0.3).
fn read_real_key() -> Result<String, String> {
    let key = std::env::var("BOT_EDICION_PRIVILEGE_KEY").map_err(|_| {
        "falta BOT_EDICION_PRIVILEGE_KEY en el entorno (key única, de un solo uso)".to_string()
    })?;
    let key = key.trim().to_string();
    if key.is_empty() {
        return Err("BOT_EDICION_PRIVILEGE_KEY está vacío".into());
    }
    if key.contains(char::is_whitespace) {
        return Err("BOT_EDICION_PRIVILEGE_KEY contiene espacios: formato inválido".into());
    }
    eprintln!(
        "[real] privilege key leída del entorno ({} caracteres, valor NUNCA se loguea)",
        key.chars().count()
    );
    Ok(key)
}

/// `Args` con la dirección del servidor real (el resto de opciones se
/// mantiene: nickname/client_version/client_platform).
fn real_args(args: &Args, target: &RealTarget) -> Args {
    let mut rargs = args.clone();
    rargs.address = format!("{}:{}", target.host, target.port);
    rargs
}

/// En el servidor real TODO lo nuestro lleva el prefijo (G5): el nickname
/// también.
fn check_nickname(nickname: &str) -> Result<(), String> {
    nickname
        .starts_with(TEST_PREFIX)
        .then_some(())
        .ok_or_else(|| {
            format!(
                "nickname {nickname:?} sin prefijo {TEST_PREFIX:?}: en el servidor real \
             todo lo nuestro lo lleva (G5)"
            )
        })
}

// ---------- 0.3R: enrolamiento ----------

/// Fallo de conexión de un modo de cliente (evidencia del fallback).
#[derive(Clone, Debug)]
struct ModeFailure {
    mode: ClientMode,
    /// Mensaje completo del error de conexión.
    display: String,
    /// Línea `error id=… msg=…` del rechazo del handshake, si lo hubo.
    refusal_line: Option<String>,
}

fn failure_of(mode: ClientMode, e: &ConnectFailure) -> ModeFailure {
    ModeFailure {
        mode,
        display: e.display.clone(),
        refusal_line: e.refusal.as_ref().map(|(_, _, line)| line.clone()),
    }
}

impl ModeFailure {
    fn quote(&self) -> String {
        match &self.refusal_line {
            Some(line) => format!("{} ({line})", self.display),
            None => self.display.clone(),
        }
    }
}

/// Conexión al servidor real probando los modos de cliente EN ORDEN
/// (teaspeak primero — camino TeaClient, D4 —; ts3 como fallback).
/// Devuelve la sesión viva, el modo que funcionó y el fallo del primero
/// si hubo fallback.
struct RealConnect {
    session: Session,
    mode: ClientMode,
    first_failure: Option<ModeFailure>,
}

async fn connect_real(args: &Args, identity: Identity, role: Role) -> Result<RealConnect, String> {
    let nickname = args.nickname.clone();
    let t0 = Instant::now();
    match Session::connect(
        args,
        identity.clone(),
        ClientMode::Teaspeak,
        &nickname,
        role,
    )
    .await
    {
        Ok(session) => {
            eprintln!(
                "[real] conectado en modo teaspeak ({:.1} s)",
                t0.elapsed().as_secs_f64()
            );
            Ok(RealConnect {
                session,
                mode: ClientMode::Teaspeak,
                first_failure: None,
            })
        }
        Err(e1) => {
            let f1 = failure_of(ClientMode::Teaspeak, &e1);
            eprintln!("[real] modo teaspeak NO conectó: {}", f1.quote());
            // El tope del fork (y de tsclientlib) es el nivel 20: si el
            // real pide más, PARAR sin consumir la key.
            if let Some(level) = demanded_level(&f1.display) {
                return Err(format!(
                    "el servidor real exige nivel de identidad {level} (> 20, tope del \
                     fork): PARANDO sin consumir la key. El usuario debe decidir (p. ej. \
                     bajar virtualserver_needed_identity_security_level)"
                ));
            }
            eprintln!("[real] reintentando en modo ts3 (fallback)…");
            match Session::connect(args, identity, ClientMode::Ts3, &nickname, role).await {
                Ok(session) => {
                    eprintln!(
                        "[real] conectado en modo ts3 ({:.1} s, fallback)",
                        t0.elapsed().as_secs_f64()
                    );
                    Ok(RealConnect {
                        session,
                        mode: ClientMode::Ts3,
                        first_failure: Some(f1),
                    })
                }
                Err(e2) => {
                    let f2 = failure_of(ClientMode::Ts3, &e2);
                    if let Some(level) = demanded_level(&f2.display) {
                        return Err(format!(
                            "el servidor real exige nivel de identidad {level} (> 20, tope \
                             del fork): PARANDO sin consumir la key"
                        ));
                    }
                    Err(format!(
                        "NINGÚN modo de cliente conectó al servidor real {}: \
                         teaspeak → {}; ts3 → {}. No se envió NINGÚN comando: la privilege \
                         key sigue sin consumir",
                        args.address,
                        f1.quote(),
                        f2.quote()
                    ))
                }
            }
        }
    }
}

/// Nivel de identidad exigido por el server, del mensaje de
/// `Error::IdentityLevel` (el fork lo tipa, no hace falta parche).
fn demanded_level(display: &str) -> Option<u8> {
    let marker = "identity of level ";
    let idx = display.find(marker)?;
    let rest = &display[idx + marker.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

pub(crate) async fn run_real_enroll(args: &Args) -> Result<(), String> {
    let target = read_real_target()?;
    let key = read_real_key()?;
    let rargs = real_args(args, &target);
    check_nickname(&rargs.nickname)?;
    eprintln!(
        "[real] 0.3R: enrolamiento en el servidor REAL {}:{} (la key es de UN solo uso)",
        target.host, target.port
    );

    // Identidad FRESCA (nunca la del fixture local). Si el archivo ya
    // existe es un re-intento/recuperación: se reutiliza (mismo UID, por
    // si la key ya se consumió en un intento anterior).
    let identity = load_or_create_identity(Path::new(REAL_IDENTITY))?;
    let uid_prefix: String = identity.key().to_pub().get_uid().chars().take(10).collect();
    let level_before = identity.level();
    eprintln!(
        "[real] identidad {} (uid {uid_prefix}…, nivel {level_before})",
        REAL_IDENTITY
    );

    // ---------- sesión 1: GUEST + consumo de la key ----------
    let t0 = Instant::now();
    let rc = connect_real(&rargs, identity, Role::RealEnroll).await?;
    let mut session = rc.session;
    let mode_used = rc.mode;
    let first_failure = rc.first_failure;
    // Por si la librería subió el nivel de la identidad durante la
    // conexión (proof-of-work del fork, máx 20): persistirla YA.
    let identity = session
        .con
        .get_options()
        .get_identity()
        .cloned()
        .ok_or("sin identidad tras conectar")?;
    save_identity(Path::new(REAL_IDENTITY), &identity)?;
    if identity.level() != level_before {
        eprintln!(
            "[real] nivel de identidad {level_before} → {} (subido por exigencia del server)",
            identity.level()
        );
    }

    let server_version = server_version(&session)?;
    let (cldbid, _clid, _book_groups, _cg) = session.own_summary()?;
    println!("== enrolamiento real (0.3R) ==");
    println!("  servidor:      {}:{}", target.host, target.port);
    println!("  versión:       {server_version}");
    println!("  modo cliente:  {}", mode_used.name());
    if let Some(f) = &first_failure {
        println!(
            "  fallback:      {} no conectó ({}); conectó {}",
            f.mode.name(),
            f.quote(),
            mode_used.name()
        );
    }
    println!("  nickname:      {}", rargs.nickname);
    println!("  uid:           {uid_prefix}…");
    println!("  cldbid:        {cldbid}");
    println!("  conectado en:  {:.1} s", t0.elapsed().as_secs_f64());

    // Grupos ANTES: `servergroupsbyclientid` + fallback al Book (como
    // guest puede devolver `error id=1281 sql empty result set` porque el
    // grupo por defecto es implícito: evidencia 0.3 local).
    let (queried_before, verdict_before) = query_groups(&mut session, cldbid).await?;
    let groups_before = if queried_before.is_empty() {
        let book_groups = book_groups_with_names(&session)?;
        println!(
            "  grupos antes:  {} (servergroupsbyclientid como guest) → Book: {}",
            verdict_before.label(),
            fmt_groups(&book_groups)
        );
        book_groups
    } else {
        println!("  grupos antes:  {}", fmt_groups(&queried_before));
        queried_before
    };

    // Consumo de la key (return_code; veredicto desde la línea `error`
    // cruda de la cinta). El rol RealEnroll del guard autoriza SOLO esta
    // excepción de token.
    let guard = CapsGuard::default();
    let spec = CmdSpec::new("privilegekeyuse").arg("token", key);
    let out = session.send(&spec, &guard).await?;
    println!("  privilegekeyuse → {}", out.verdict.label());
    for line in out.raw_in.iter().take(10) {
        println!("     < {}", redact_line(line));
    }
    if !out.verdict.is_ok() {
        let _ = session.disconnect().await;
        return Err(format!(
            "privilegekeyuse RECHAZADA por el servidor real: {}. NO se intenta \
             ninguna escritura ni comando alternativo (la key era de un solo uso). \
             Respuesta cruda arriba; evidencia completa en el log (token= redactado)",
            out.verdict.label()
        ));
    }

    // Grupos DESPUÉS (con reintentos: la asignación puede tardar).
    let mut groups_after: Vec<(u64, String)> = Vec::new();
    for attempt in 1..=GROUP_QUERY_TRIES {
        if attempt > 1 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let (groups, verdict) = query_groups(&mut session, cldbid).await?;
        if !groups.is_empty() {
            groups_after = groups;
            break;
        }
        eprintln!(
            "[real] grupos tras la key sin datos aún (intento {attempt}/{GROUP_QUERY_TRIES}: {})",
            verdict.label()
        );
    }
    if groups_after.is_empty() {
        eprintln!("[real] WARN consulta vacía tras la key → grupos del Book");
        groups_after = book_groups_with_names(&session)?;
    }
    println!("  grupos después: {}", fmt_groups(&groups_after));

    // Cierre limpio de la sesión 1 (el enrolamiento vive en el server).
    if let Err(e) = session.disconnect().await {
        eprintln!("[real] WARN cierre sesión 1: {e}");
    }

    // ---------- sesión 2: RECONEXIÓN con la MISMA identidad ----------
    eprintln!("[real] sesión 2: reconectando con la MISMA identidad (persistencia)…");
    let mut s2 = connect_retry(&rargs, identity.clone(), mode_used, Role::RealEnroll).await?;
    let (cldbid2, _, _, _) = s2.own_summary()?;
    let (mut groups_reconnect, verdict2) = query_groups(&mut s2, cldbid2).await?;
    if groups_reconnect.is_empty() {
        eprintln!(
            "[real] WARN consulta tras reconectar: {} → grupos del Book",
            verdict2.label()
        );
        groups_reconnect = book_groups_with_names(&s2)?;
    }
    if cldbid2 != cldbid {
        eprintln!(
            "[real] WARN cldbid cambió tras reconectar ({cldbid} → {cldbid2}): ¿server \
             reiniciado?"
        );
    }
    println!(
        "  reconexión:    cldbid={cldbid2} grupos {}",
        fmt_groups(&groups_reconnect)
    );
    let _ = s2.disconnect().await;

    // ---------- verificación: un grupo Server Admin persiste ----------
    let admin_after = find_admin_group(&groups_after);
    let admin_reconnect = find_admin_group(&groups_reconnect);
    let (admin_ok, admin_note) = match (&admin_after, &admin_reconnect) {
        (Some(a), Some(r)) => (
            true,
            format!(
                "Server Admin presente tras la key (sgid {} {}) y tras reconectar \
                 (sgid {} {})",
                a.0, a.1, r.0, r.1
            ),
        ),
        _ => {
            let added: Vec<String> = groups_after
                .iter()
                .filter(|(g, _)| !groups_before.iter().any(|(b, _)| b == g))
                .map(|(g, n)| format!("{g} ({n})"))
                .collect();
            (
                false,
                format!(
                    "falta el grupo Server Admin (tras la key: {:?}; tras reconectar: {:?}); \
                     añadidos respecto de antes: {added:?}",
                    admin_after, admin_reconnect
                ),
            )
        }
    };
    if !admin_ok {
        return Err(format!(
            "enrolamiento real NO verificado: {admin_note}. La key puede haber quedado \
             consumida sin asignar el grupo: el usuario debe decidir. Identidad guardada en \
             {REAL_IDENTITY}"
        ));
    }
    println!("  verificación:  {admin_note}");

    // ---------- JSON (sin ningún secreto) ----------
    let enrollment = RealEnrollment {
        host: target.host.clone(),
        port: target.port,
        server_version,
        client_mode_used: mode_used.name().to_string(),
        nickname: rargs.nickname.clone(),
        uid_prefix,
        cldbid,
        groups_before,
        groups_after,
        groups_after_reconnect: groups_reconnect,
        first_mode_failure: first_failure,
        identity_level: identity.level(),
        connect_secs: t0.elapsed().as_secs_f64(),
        timestamp: unix_now(),
    };
    write_real_enrollment_json(Path::new(REAL_ENROLLMENT_JSON), &enrollment)?;
    println!("== enrolamiento real OK: identidad EDITOR permanente ==");
    println!("  resultado:     {REAL_ENROLLMENT_JSON}");
    Ok(())
}

/// Resultado del enrolamiento real, volcado a real_enrollment.json.
struct RealEnrollment {
    host: String,
    port: u16,
    server_version: String,
    client_mode_used: String,
    nickname: String,
    uid_prefix: String,
    cldbid: u64,
    groups_before: Vec<(u64, String)>,
    groups_after: Vec<(u64, String)>,
    groups_after_reconnect: Vec<(u64, String)>,
    first_mode_failure: Option<ModeFailure>,
    identity_level: u8,
    connect_secs: f64,
    timestamp: u64,
}

// ---------- 0.4R: comparación + smoke ----------

/// Una captura de `permissionlist` del real por modo de cliente.
struct ModeCapture {
    mode: ClientMode,
    server_version: String,
    capture: Option<PermissionListCapture>,
    /// Fallo de CONEXIÓN del modo (evidencia: el modo que no conecta).
    failure: Option<ModeFailure>,
}

/// Evidencia estructurada de la ejecución 0.4R.
struct RealRun {
    mode: ClientMode,
    server_version: String,
    records: Vec<CmdRecord>,
    /// Fallos acumulados (veredictos no-OK, read-backs incompletos…).
    failures: Vec<String>,
    /// Entidades `[mcp-test]` borradas en el barrido final.
    cleanup_deleted: Vec<String>,
    /// Escaneos frescos finales: (listado, restos `[mcp-test]`).
    final_scans: Vec<(String, Vec<String>)>,
    /// Cero `[mcp-test]` en los escaneos frescos.
    clean: bool,
    /// Grupo admin visto en la reconexión final.
    admin_group: Option<(u64, String)>,
    captured_at: u64,
}

impl RealRun {
    fn new(mode: ClientMode) -> Self {
        Self {
            mode,
            server_version: String::new(),
            records: Vec::new(),
            failures: Vec::new(),
            cleanup_deleted: Vec::new(),
            final_scans: Vec::new(),
            clean: true,
            admin_group: None,
            captured_at: unix_now(),
        }
    }

    fn push(&mut self, rec: CmdRecord) {
        eprintln!(
            "[real] {} — {}: {} → {}",
            rec.family,
            rec.label,
            rec.cmd.split(' ').next().unwrap_or(&rec.cmd),
            rec.verdict.label()
        );
        self.records.push(rec);
    }
}

pub(crate) async fn run_real_caps(args: &Args) -> Result<(), String> {
    let target = read_real_target()?;
    let rargs = real_args(args, &target);
    check_nickname(&rargs.nickname)?;

    // Identidad real + modo ganador del enrolamiento (0.3R).
    if !Path::new(REAL_IDENTITY).exists() {
        return Err(format!(
            "falta {REAL_IDENTITY}: ejecuta primero --mode real-enroll (consume la key \
             UNA sola vez)"
        ));
    }
    let identity = load_or_create_identity(Path::new(REAL_IDENTITY))?;
    let mode_used = enrolled_mode()?;
    println!("== 0.4R: comparación real ==");
    println!("  servidor:      {}:{}", target.host, target.port);
    println!("  modo ganador (0.3R): {}", mode_used.name());

    // ---------- 1. permissionlist en AMBOS modos ----------
    let mut captures: Vec<ModeCapture> = Vec::new();
    for mode in [ClientMode::Teaspeak, ClientMode::Ts3] {
        eprintln!("[real] permissionlist en modo {}…", mode.name());
        let connected = Session::connect(
            &rargs,
            identity.clone(),
            mode,
            &rargs.nickname,
            Role::RealEnroll,
        )
        .await;
        let mut mc = ModeCapture {
            mode,
            server_version: String::new(),
            capture: None,
            failure: None,
        };
        match connected {
            Ok(mut s) => {
                mc.server_version = server_version(&s)?;
                match capture_permissionlist(&mut s).await {
                    Ok(capture) => mc.capture = Some(capture),
                    Err(e) => {
                        mc.failure = Some(ModeFailure {
                            mode,
                            display: format!("permissionlist falló: {e}"),
                            refusal_line: None,
                        })
                    }
                }
                let _ = s.disconnect().await;
            }
            Err(e) => {
                let f = failure_of(mode, &e);
                eprintln!(
                    "[real] el modo {} NO conectó para permissionlist: {}",
                    mode.name(),
                    f.quote()
                );
                mc.failure = Some(f);
            }
        }
        // Pausa entre conexiones: el real puede contar clones por IP
        // durante una ventana (evidencia K2 local).
        tokio::time::sleep(Duration::from_secs(2)).await;
        captures.push(mc);
    }

    // Archivos data/live (misma forma que las capturas locales; slug con
    // la versión REAL sanitizada para no pisar jamás los archivos 1.5.6
    // del fixture).
    for mc in &captures {
        let Some(capture) = &mc.capture else {
            continue;
        };
        let path = write_permissionlist_file(&mc.server_version, mc.mode, capture)?;
        println!(
            "  permissionlist ({}): {} permisos, {} límites → {path}",
            mc.mode.name(),
            capture.perms.len(),
            capture.boundaries.len()
        );
    }
    if captures.iter().all(|c| c.capture.is_none()) {
        return Err(
            "no se pudo capturar el permissionlist del servidor real en NINGÚN modo".into(),
        );
    }

    // Nombres normalizados del real (para elegir el permiso exclusivo del
    // lote y para la comparación).
    let real_names = |mode: ClientMode| -> HashSet<String> {
        captures
            .iter()
            .find(|c| c.mode == mode && c.capture.is_some())
            .map(|c| {
                c.capture
                    .as_ref()
                    .map(|cap| {
                        cap.perms
                            .iter()
                            .map(|p| normalize_permsid(&p.name))
                            .collect::<HashSet<_>>()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    };
    let real_version = captures
        .iter()
        .find(|c| !c.server_version.is_empty())
        .map(|c| c.server_version.clone())
        .unwrap_or_default();

    // ---------- 2. write smoke (guard activo, [mcp-test]) ----------
    let mut run = RealRun::new(mode_used);
    run.server_version = real_version.clone();
    let smoke_names = real_names(mode_used);
    let smoke = run_write_smoke(&mut run, &rargs, identity.clone(), mode_used, &smoke_names).await;
    if let Err(e) = &smoke {
        run.failures.push(format!("smoke fatal: {e}"));
    }

    // ---------- 3. barrido + escaneos frescos + reconexión final ----------
    let final_check = final_reconnect_and_verify(&mut run, &rargs, identity, mode_used).await;
    if let Err(e) = &final_check {
        run.failures.push(format!("verificación final fatal: {e}"));
    }

    // ---------- artifacts (SIEMPRE, aunque algo fallara) ----------
    if let Err(e) = write_real_caps_json(&run) {
        eprintln!("[real] WARN escribiendo {REAL_CAPS_JSON}: {e}");
    }
    if let Err(e) = write_real_doc_section(&captures, &run) {
        eprintln!("[real] WARN escribiendo la sección «Servidor real»: {e}");
    }
    println!("  evidencia:     {REAL_CAPS_JSON}");
    println!("  doc:           {MODE_COMPARISON_DOC} (## Servidor real)");

    let ok = run.failures.is_empty() && run.clean && run.admin_group.is_some();
    if !ok {
        let mut summary = String::from("0.4R con fallos:");
        for f in &run.failures {
            summary.push_str(&format!("\n  - {f}"));
        }
        if !run.clean {
            summary.push_str("\n  - quedaron entidades [mcp-test] en el servidor real");
        }
        if run.admin_group.is_none() {
            summary.push_str("\n  - la reconexión final NO muestra el grupo Server Admin");
        }
        return Err(summary);
    }
    println!("== 0.4R OK: cero [mcp-test] y el enrolamiento sigue vivo ==");
    Ok(())
}

/// `permissionlist` completo en una sesión ya conectada.
async fn capture_permissionlist(session: &mut Session) -> Result<PermissionListCapture, String> {
    let guard = CapsGuard::default();
    let spec = CmdSpec::new("permissionlist").timeout(crate::caps::LONG_TIMEOUT);
    let out = session.send(&spec, &guard).await?;
    let capture = parse_permissionlist(&out.raw_in);
    if capture.perms.is_empty() {
        return Err(format!(
            "permissionlist sin entradas ({})",
            out.verdict.label()
        ));
    }
    if !out.verdict.is_ok() {
        eprintln!(
            "[real] WARN permissionlist veredicto {} pero {} entradas capturadas",
            out.verdict.label(),
            capture.perms.len()
        );
    }
    Ok(capture)
}

/// Escribe `data/live/permissionlist_<slug>_<modo>.json` con la MISMA
/// forma que las capturas locales (report::permissionlist_to_json).
fn write_permissionlist_file(
    version: &str,
    mode: ClientMode,
    capture: &PermissionListCapture,
) -> Result<String, String> {
    let slug = version_slug(version);
    let path = format!(
        "{LOCAL_LIST_DIR}/permissionlist_{slug}_{}.json",
        mode.name()
    );
    let mut run = crate::caps::CapsRun::new(mode, version.to_string());
    run.permissionlist = capture.clone();
    let json = report::permissionlist_to_json(&run);
    write_pretty(Path::new(&path), &json)?;
    Ok(path)
}

/// Slug de versión para el nombre de archivo: "TeaSpeak 1.5.6 [Build:
/// 1622030009]" → "1.5.6-1622030009". SIN build → sufijo "-real": las
/// capturas LOCALES se llaman `permissionlist_1.5.6_<modo>.json` (sin
/// sufijo) y el fixture local debe quedar intacto.
fn version_slug(version: &str) -> String {
    let ver = version
        .strip_prefix("TeaSpeak ")
        .map(|rest| rest.split([' ', '[']).next().unwrap_or(rest).to_string())
        .unwrap_or_default();
    let build = version
        .split_once("Build:")
        .map(|(_, rest)| {
            let digits: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == ' ')
                .collect();
            digits.trim().to_string()
        })
        .unwrap_or_default();
    let sanitize = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    let base = if ver.is_empty() {
        sanitize(version)
    } else {
        sanitize(&ver)
    };
    if build.is_empty() {
        format!("{base}-real")
    } else {
        format!("{base}-{}", sanitize(&build))
    }
}

/// El smoke de escritura real (0.4R): SOLO `[mcp-test]`, guard activo,
/// lote de 4 permisos en UN comando y read-backs verificados.
async fn run_write_smoke(
    run: &mut RealRun,
    args: &Args,
    identity: Identity,
    mode: ClientMode,
    real_perm_names: &HashSet<String>,
) -> Result<(), String> {
    let fam_grp: &'static str = "R. Server groups";
    let fam_chan: &'static str = "R. Channels";
    println!("== write smoke real (guard activo, prefijo {TEST_PREFIX}) ==");

    let mut session = Session::connect(args, identity, mode, &args.nickname, Role::Admin)
        .await
        .map_err(|e| format!("conectando el admin real: {}", e.display))?;
    let (own_cldbid, own_clid, _, _) = session.own_summary()?;
    let mut guard = CapsGuard {
        own_cldbid,
        default_cid: Some(session.default_channel()?),
        ..Default::default()
    };
    guard.allowed_clids.insert(own_clid);

    // ---------- grupo de servidor ----------
    let before_groups = list_server_groups(&mut session, &guard).await?;
    let spec = CmdSpec::new("servergroupadd")
        .arg("name", format!("{TEST_PREFIX} R-grp"))
        .arg("type", "1");
    let out = step(
        run,
        &mut session,
        &guard,
        fam_grp,
        "servergroupadd [mcp-test] R-grp",
        &spec,
    )
    .await?;
    let after_groups = list_server_groups(&mut session, &guard).await?;
    let sgid = resolve_new_id(&out, "sgid", &before_groups, &after_groups)?
        .ok_or("servergroupadd sin sgid resuelto (diff de listados y respuesta)")?;
    guard.test_sgids.insert(sgid);
    println!("    sgid resuelto: {sgid}");
    let sgid_s = sgid.to_string();

    // LOTE: 4 permisos en UN solo comando: 2 normales + 1 exclusivo de
    // TeaSpeak QUE EXISTE en el real + b_playlist_create.
    let exclusive = pick_exclusive(real_perm_names);
    let perms: [(&str, &str); 4] = [
        ("b_channel_create_temporary", "1"),
        ("i_channel_modify_power", "50"),
        (exclusive, "1"),
        ("b_playlist_create", "1"),
    ];
    // Si el exclusivo elegido ES b_playlist_create (el 1.º falta en el
    // real), el 4.º pasa a otro exclusivo existente para no duplicar.
    let fourth = if exclusive == "b_playlist_create" {
        TEASPEAK_EXCLUSIVE
            .iter()
            .find(|p| **p != "b_playlist_create" && real_perm_names.contains(**p))
            .copied()
            .unwrap_or("i_channel_needed_join_power")
    } else {
        "b_playlist_create"
    };
    let mut batch = CmdSpec::new("servergroupaddperm")
        .arg("sgid", sgid_s.clone())
        .arg("permsid", perms[0].0)
        .arg("permvalue", perms[0].1)
        .arg("permnegated", "0")
        .arg("permskip", "0");
    for (sid, val) in &perms[1..3] {
        batch = batch.part(vec![
            Arg::Val("permsid", (*sid).into()),
            Arg::Val("permvalue", (*val).into()),
            Arg::Val("permnegated", "0".into()),
            Arg::Val("permskip", "0".into()),
        ]);
    }
    batch = batch.part(vec![
        Arg::Val("permsid", fourth.into()),
        Arg::Val(
            "permvalue",
            if fourth == "i_channel_needed_join_power" {
                "10".into()
            } else {
                "1".into()
            },
        ),
        Arg::Val("permnegated", "0".into()),
        Arg::Val("permskip", "0".into()),
    ]);
    let batch_perms = [perms[0].0, perms[1].0, perms[2].0, fourth];
    step(
        run,
        &mut session,
        &guard,
        fam_grp,
        "servergroupaddperm LOTE (4 permisos, 1 comando)",
        &batch,
    )
    .await?;

    // Read-back: `servergrouppermlist -permsid` (nombres NORMALIZADOS).
    let spec = CmdSpec::new("servergrouppermlist")
        .arg("sgid", sgid_s.clone())
        .flag("-permsid");
    let out = step(
        run,
        &mut session,
        &guard,
        fam_grp,
        "servergrouppermlist -permsid (read-back)",
        &spec,
    )
    .await?;
    let read_back: HashSet<String> = out
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifyservergrouppermlist"))
        .flat_map(|l| l.split('|'))
        .filter_map(|p| {
            p.split_once("permsid=")
                .map(|(_, rest)| rest.split(' ').next().unwrap_or("").to_string())
        })
        .map(|n| normalize_permsid(&n))
        .collect();
    println!("    read-back del lote:");
    for line in out.raw_in.iter().filter(|l| l.starts_with("notify")) {
        println!("     < {}", redact_line(line));
    }
    let mut missing: Vec<&str> = Vec::new();
    for p in batch_perms {
        if read_back.contains(p) {
            println!("    read-back: {p} PRESENTE");
        } else {
            missing.push(p);
            println!("    read-back: {p} AUSENTE");
        }
    }
    if !missing.is_empty() {
        run.failures
            .push(format!("read-back del lote incompleto: faltan {missing:?}"));
    }

    // Borrado del lote (parts; fallback 1 a 1 como en la matriz local).
    let mut del = CmdSpec::new("servergroupdelperm")
        .arg("sgid", sgid_s.clone())
        .arg("permsid", batch_perms[0]);
    for sid in &batch_perms[1..] {
        del = del.part(vec![Arg::Val("permsid", (*sid).into())]);
    }
    let out = step(
        run,
        &mut session,
        &guard,
        fam_grp,
        "servergroupdelperm LOTE (4 permisos)",
        &del,
    )
    .await?;
    if !out.verdict.is_ok() {
        for sid in batch_perms {
            let spec = CmdSpec::new("servergroupdelperm")
                .arg("sgid", sgid_s.clone())
                .arg("permsid", sid);
            step(
                run,
                &mut session,
                &guard,
                fam_grp,
                &format!("servergroupdelperm {sid}"),
                &spec,
            )
            .await?;
        }
    }

    // Borrado del grupo.
    let spec = CmdSpec::new("servergroupdel")
        .arg("sgid", sgid_s.clone())
        .arg("force", "1");
    step(
        run,
        &mut session,
        &guard,
        fam_grp,
        "servergroupdel (force=1)",
        &spec,
    )
    .await?;
    guard.test_sgids.remove(&sgid);

    // ---------- canales ----------
    let before_channels = list_channels(&mut session, &guard).await?;
    let spec = CmdSpec::new("channelcreate")
        .arg("cpid", "0")
        .arg("channel_name", format!("{TEST_PREFIX} R-chan"))
        .arg("channel_flag_permanent", "1");
    let out = step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channelcreate [mcp-test] R-chan",
        &spec,
    )
    .await?;
    let after_channels = list_channels(&mut session, &guard).await?;
    let r_chan = resolve_new_id(&out, "cid", &before_channels, &after_channels)?
        .ok_or("channelcreate R-chan sin cid resuelto")?;
    guard.test_cids.insert(r_chan);

    // Hijo: nace top-level y se MUEVE bajo el padre (camino probado en el
    // fixture local; channelmove también es parte del smoke).
    let spec = CmdSpec::new("channelcreate")
        .arg("cpid", "0")
        .arg("channel_name", format!("{TEST_PREFIX} R-sub"))
        .arg("channel_flag_permanent", "1");
    let out = step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channelcreate [mcp-test] R-sub",
        &spec,
    )
    .await?;
    let after_sub = list_channels(&mut session, &guard).await?;
    let r_sub = resolve_new_id(&out, "cid", &after_channels, &after_sub)?
        .ok_or("channelcreate R-sub sin cid resuelto")?;
    guard.test_cids.insert(r_sub);
    let spec = CmdSpec::new("channelmove")
        .arg("cid", r_sub.to_string())
        .arg("cpid", r_chan.to_string());
    step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channelmove (R-sub bajo R-chan)",
        &spec,
    )
    .await?;

    // Permiso del canal + read-back + borrado.
    let spec = CmdSpec::new("channeladdperm")
        .arg("cid", r_chan.to_string())
        .arg("permsid", "i_channel_needed_join_power")
        .arg("permvalue", "10");
    step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channeladdperm i_channel_needed_join_power=10",
        &spec,
    )
    .await?;
    let spec = CmdSpec::new("channelpermlist")
        .arg("cid", r_chan.to_string())
        .flag("-permsid");
    let out = step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channelpermlist -permsid (read-back)",
        &spec,
    )
    .await?;
    let chan_read_back: HashSet<String> = out
        .raw_in
        .iter()
        .filter(|l| l.starts_with("notifychannelpermlist"))
        .flat_map(|l| l.split('|'))
        .filter_map(|p| {
            p.split_once("permsid=")
                .map(|(_, rest)| rest.split(' ').next().unwrap_or("").to_string())
        })
        .map(|n| normalize_permsid(&n))
        .collect();
    for line in out.raw_in.iter().filter(|l| l.starts_with("notify")) {
        println!("     < {}", redact_line(line));
    }
    if chan_read_back.contains("i_channel_needed_join_power") {
        println!("    read-back: i_channel_needed_join_power PRESENTE");
    } else {
        run.failures
            .push("read-back del channeladdperm: i_channel_needed_join_power AUSENTE".into());
        println!("    read-back: i_channel_needed_join_power AUSENTE");
    }

    let spec = CmdSpec::new("channeldelperm")
        .arg("cid", r_chan.to_string())
        .arg("permsid", "i_channel_needed_join_power");
    step(run, &mut session, &guard, fam_chan, "channeldelperm", &spec).await?;

    // Borrado: HIJO primero, luego el padre (G1-disciplina de orden).
    let spec = CmdSpec::new("channeldelete")
        .arg("cid", r_sub.to_string())
        .arg("force", "1");
    step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channeldelete R-sub (hijo primero, force=1)",
        &spec,
    )
    .await?;
    guard.test_cids.remove(&r_sub);
    let spec = CmdSpec::new("channeldelete")
        .arg("cid", r_chan.to_string())
        .arg("force", "1");
    step(
        run,
        &mut session,
        &guard,
        fam_chan,
        "channeldelete R-chan (padre, force=1)",
        &spec,
    )
    .await?;
    guard.test_cids.remove(&r_chan);

    let _ = session.disconnect().await;
    Ok(())
}

/// Permiso exclusivo de TeaSpeak para el lote: el primero de la lista
/// que exista en el permissionlist REAL (por si el real difiere del
/// local).
fn pick_exclusive(real: &HashSet<String>) -> &'static str {
    for p in TEASPEAK_EXCLUSIVE {
        if real.contains(p) {
            return p;
        }
    }
    // El real no tiene ninguno: b_playlist_create igualmente (el
    // veredicto del server será la evidencia).
    "b_playlist_create"
}

/// Envía un comando del smoke, registra su evidencia y devuelve el
/// resultado. SIEMPRE duerme el paso antiflood entre comandos.
async fn step(
    run: &mut RealRun,
    session: &mut Session,
    guard: &CapsGuard,
    family: &'static str,
    label: &str,
    spec: &CmdSpec,
) -> Result<crate::caps::session::CmdOutcome, String> {
    let rendered = spec.render(true);
    // El guard rechaza la petición ANTES de enviarla (disciplina).
    let outcome = session.send(spec, guard).await?;
    let ok = outcome.verdict.is_ok();
    run.push(CmdRecord {
        family,
        label: label.into(),
        cmd: rendered,
        verdict: outcome.verdict.clone(),
        response: outcome.raw_in.iter().map(|l| redact_line(l)).collect(),
        notes: Vec::new(),
    });
    if !ok {
        run.failures
            .push(format!("{family} / {label}: {}", outcome.verdict.label()));
        for line in outcome.raw_in.iter().take(4) {
            eprintln!("[real]   < {}", redact_line(line));
        }
    }
    tokio::time::sleep(SMOKE_PAUSE).await;
    Ok(outcome)
}

/// Reconexión FRESCA (burst nuevo), barrido de restos, escaneos frescos
/// de cero `[mcp-test]` y comprobación de que el enrolamiento sigue vivo.
async fn final_reconnect_and_verify(
    run: &mut RealRun,
    args: &Args,
    identity: Identity,
    mode: ClientMode,
) -> Result<(), String> {
    println!("== limpieza y verificación final ==");
    let mut session = connect_retry(args, identity, mode, Role::Admin).await?;

    // Barrido de restos (disciplina: corre SIEMPRE aunque el smoke fuera
    // bien; si algo quedó, esto lo borra y se registra).
    sweep_leftovers(run, &mut session).await?;

    // Escaneos FRESCOS: Book/burst (channellist explícito con fallback al
    // Book de esta conexión nueva) + servergrouplist + channelgrouplist.
    let guard = CapsGuard::default();
    let channels = list_channels(&mut session, &guard).await?;
    let groups = list_server_groups(&mut session, &guard).await?;
    let cgroups = list_channel_groups(&mut session, &guard).await?;
    for (what, items) in [
        ("channellist (Book/burst fresco)", channels),
        ("servergrouplist", groups),
        ("channelgrouplist", cgroups),
    ] {
        let leftovers: Vec<String> = items
            .iter()
            .filter(|(_, name)| name.starts_with(TEST_PREFIX))
            .map(|(id, name)| format!("{name} (id={id})"))
            .collect();
        println!("  {what}: {} entidades {TEST_PREFIX}", leftovers.len());
        for l in &leftovers {
            eprintln!("[real]   resto: {l}");
        }
        if !leftovers.is_empty() {
            run.clean = false;
        }
        run.final_scans.push((what.into(), leftovers));
    }

    // El enrolamiento sigue vivo: grupo Server Admin en la reconexión.
    let (cldbid, _, _, _) = session.own_summary()?;
    let (mut own_groups, verdict) = query_groups(&mut session, cldbid).await?;
    if own_groups.is_empty() {
        eprintln!(
            "[real] WARN consulta de grupos final: {} → Book",
            verdict.label()
        );
        own_groups = book_groups_with_names(&session)?;
    }
    match find_admin_group(&own_groups) {
        Some((sgid, name)) => {
            run.admin_group = Some((sgid, name.clone()));
            println!("  enrolamiento vivo: {name} (sgid {sgid}) presente en la reconexión final");
        }
        None => {
            eprintln!(
                "[real] la reconexión final NO muestra el grupo Server Admin: {}",
                fmt_groups(&own_groups)
            );
        }
    }
    let _ = session.disconnect().await;
    Ok(())
}

/// Barrido de entidades `[mcp-test]` del servidor real (canales hijos
/// primero por rondas, grupos de servidor y de canal). Igual que la
/// limpieza de la matriz local: registra cada borrado en el guard ANTES
/// de enviarlo.
async fn sweep_leftovers(run: &mut RealRun, session: &mut Session) -> Result<(), String> {
    let fam: &'static str = "R. Cleanup";
    let (own_cldbid, _, _, _) = session.own_summary()?;
    let mut guard = CapsGuard {
        own_cldbid,
        default_cid: Some(session.default_channel()?),
        ..Default::default()
    };

    // Canales [mcp-test], hojas primero (rondas).
    for _round in 0..8 {
        let channels = list_channels(session, &guard).await?;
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
            .map(|(c, _)| channel_parent(session, *c))
            .collect();
        let leaves: Vec<u64> = test
            .iter()
            .zip(&parents)
            .filter(|(_, p)| **p == 0 || !test_ids.contains(p))
            .map(|((c, _), _)| *c)
            .collect();
        let mut deleted_round = 0;
        for cid in leaves {
            guard.test_cids.insert(cid);
            let spec = CmdSpec::new("channeldelete")
                .arg("cid", cid.to_string())
                .arg("force", "1");
            let out = step(
                run,
                session,
                &guard,
                fam,
                &format!("channeldelete (barrido cid={cid})"),
                &spec,
            )
            .await;
            if let Ok(out) = &out
                && out.verdict.is_ok()
            {
                deleted_round += 1;
                guard.test_cids.remove(&cid);
                run.cleanup_deleted.push(format!("channel cid={cid}"));
            }
        }
        if deleted_round == 0 {
            run.failures
                .push(format!("barrido de canales: quedan sin borrar {:?}", test));
            break;
        }
    }

    // Grupos de servidor [mcp-test].
    let groups = list_server_groups(session, &guard).await?;
    for (sgid, name) in groups {
        if !name.starts_with(TEST_PREFIX) {
            continue;
        }
        guard.test_sgids.insert(sgid);
        let spec = CmdSpec::new("servergroupdel")
            .arg("sgid", sgid.to_string())
            .arg("force", "1");
        let out = step(
            run,
            session,
            &guard,
            fam,
            &format!("servergroupdel (barrido {name:?})"),
            &spec,
        )
        .await;
        if let Ok(out) = &out
            && out.verdict.is_ok()
        {
            run.cleanup_deleted
                .push(format!("servergroup sgid={sgid} {name:?}"));
        }
    }

    // Grupos de canal [mcp-test].
    let cgroups = list_channel_groups(session, &guard).await?;
    for (cgid, name) in cgroups {
        if !name.starts_with(TEST_PREFIX) {
            continue;
        }
        guard.test_cgids.insert(cgid);
        let spec = CmdSpec::new("channelgroupdel")
            .arg("cgid", cgid.to_string())
            .arg("force", "1");
        let out = step(
            run,
            session,
            &guard,
            fam,
            &format!("channelgroupdel (barrido {name:?})"),
            &spec,
        )
        .await;
        if let Ok(out) = &out
            && out.verdict.is_ok()
        {
            run.cleanup_deleted
                .push(format!("channelgroup cgid={cgid} {name:?}"));
        }
    }
    Ok(())
}

// ---------- helpers de sesión ----------

/// `servergroupsbyclientid cldbid=<id>`: los grupos (sgid, nombre) del
/// notify + el veredicto (como guest puede ser `error id=1281`).
async fn query_groups(
    session: &mut Session,
    cldbid: u64,
) -> Result<(Vec<(u64, String)>, Verdict), String> {
    let guard = CapsGuard::default();
    let spec = CmdSpec::new("servergroupsbyclientid").arg("cldbid", cldbid.to_string());
    let out = session.send(&spec, &guard).await?;
    let mut groups: Vec<(u64, String)> = Vec::new();
    for line in &out.raw_in {
        if line.starts_with("notifyservergroupsbyclientid") {
            groups.extend(parts_of(line, &["sgid", "name"]));
        }
    }
    groups.sort_by_key(|(g, _)| *g);
    Ok((groups, out.verdict))
}

/// Conexión con reintentos (para RE-conexiones: el real puede contar
/// clones por IP en una ventana de ~30 s; K2 local).
async fn connect_retry(
    args: &Args,
    identity: Identity,
    mode: ClientMode,
    role: Role,
) -> Result<Session, String> {
    let mut last = String::new();
    for attempt in 1..=RECONNECT_TRIES {
        if attempt > 1 {
            tokio::time::sleep(RECONNECT_PAUSE).await;
            eprintln!("[real] reintento de conexión {attempt}/{RECONNECT_TRIES}…");
        }
        match Session::connect(args, identity.clone(), mode, &args.nickname, role).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                last = e.display.clone();
                eprintln!("[real] conexión fallida: {}", failure_of(mode, &e).quote());
            }
        }
    }
    Err(format!(
        "sin conexión tras {RECONNECT_TRIES} intentos: {last}"
    ))
}

/// Versión del server tal cual el Book.
fn server_version(session: &Session) -> Result<String, String> {
    let book = session
        .con
        .get_state()
        .map_err(|e| format!("get_state: {e}"))?;
    Ok(book.server.version.clone())
}

/// Grupos propios del Book (ids) con nombres del propio Book, ordenados.
fn book_groups_with_names(session: &Session) -> Result<Vec<(u64, String)>, String> {
    let book = session
        .con
        .get_state()
        .map_err(|e| format!("get_state: {e}"))?;
    let Some(me) = book.clients.get(&book.own_client) else {
        return Ok(Vec::new());
    };
    let mut ids: Vec<u64> = me.server_groups.iter().map(|g| g.0).collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids
        .into_iter()
        .map(|id| {
            let name = book
                .server_groups
                .values()
                .find(|g| g.id.0 == id)
                .map(|g| g.name.clone())
                .unwrap_or_default();
            (id, name)
        })
        .collect())
}

/// El grupo Server Admin (G2: el nombre canónico de la plantilla que
/// otorga la privilege key). Fallback: un grupo cuyo nombre contenga
/// «admin» (evidencia de qué grupo concedió realmente la key).
fn find_admin_group(groups: &[(u64, String)]) -> Option<(u64, String)> {
    groups
        .iter()
        .find(|(_, name)| name.trim().eq_ignore_ascii_case("server admin"))
        .cloned()
        .or_else(|| {
            groups
                .iter()
                .find(|(_, name)| name.trim().to_ascii_lowercase().contains("admin"))
                .cloned()
        })
}

fn fmt_groups(groups: &[(u64, String)]) -> String {
    if groups.is_empty() {
        return "[]".into();
    }
    let parts: Vec<String> = groups
        .iter()
        .map(|(g, n)| {
            if n.is_empty() {
                format!("{g}")
            } else {
                format!("{g} ({n})")
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// Modo de cliente ganador del enrolamiento (0.3R).
fn enrolled_mode() -> Result<ClientMode, String> {
    let text = std::fs::read_to_string(REAL_ENROLLMENT_JSON)
        .map_err(|e| format!("leyendo {REAL_ENROLLMENT_JSON}: {e} (¿0.3R completado?)"))?;
    let json = J::parse(&text).map_err(|e| format!("parseando {REAL_ENROLLMENT_JSON}: {e}"))?;
    let mode = json
        .get("client_mode_used")
        .and_then(|v| v.as_str())
        .ok_or("sin client_mode_used en real_enrollment.json")?;
    ClientMode::parse(mode)
}

// ---------- JSON + doc ----------

fn write_pretty(path: &Path, json: &J) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("creando {}: {e}", parent.display()))?;
    }
    std::fs::write(path, json.to_pretty())
        .map_err(|e| format!("escribiendo {}: {e}", path.display()))
}

fn groups_json(groups: &[(u64, String)]) -> J {
    J::Arr(
        groups
            .iter()
            .map(|(g, n)| {
                J::Obj(vec![
                    ("sgid".into(), J::num(*g as f64)),
                    ("name".into(), J::str(n.clone())),
                ])
            })
            .collect(),
    )
}

fn write_real_enrollment_json(path: &Path, e: &RealEnrollment) -> Result<(), String> {
    let fallback = match &e.first_mode_failure {
        Some(f) => J::Obj(vec![
            ("mode".into(), J::str(f.mode.name())),
            ("error".into(), J::str(f.display.clone())),
            match &f.refusal_line {
                Some(l) => ("refusal_line".into(), J::str(l.clone())),
                None => ("refusal_line".into(), J::Null),
            },
        ]),
        None => J::Null,
    };
    let json = J::Obj(vec![
        ("host".into(), J::str(e.host.clone())),
        ("port".into(), J::num(e.port as f64)),
        ("server_version".into(), J::str(e.server_version.clone())),
        (
            "client_mode_used".into(),
            J::str(e.client_mode_used.clone()),
        ),
        ("nickname".into(), J::str(e.nickname.clone())),
        ("uid_prefix".into(), J::str(e.uid_prefix.clone())),
        ("cldbid".into(), J::num(e.cldbid as f64)),
        ("groups_before".into(), groups_json(&e.groups_before)),
        ("groups_after".into(), groups_json(&e.groups_after)),
        (
            "groups_after_reconnect".into(),
            groups_json(&e.groups_after_reconnect),
        ),
        ("client_mode_fallback".into(), fallback),
        ("identity_level".into(), J::num(e.identity_level as f64)),
        ("connect_secs".into(), J::num(e.connect_secs)),
        ("timestamp".into(), J::num(e.timestamp as f64)),
    ]);
    write_pretty(path, &json)
}

fn write_real_caps_json(run: &RealRun) -> Result<(), String> {
    let records: Vec<J> = run
        .records
        .iter()
        .map(|r| {
            J::Obj(vec![
                ("family".into(), J::str(r.family)),
                ("label".into(), J::str(r.label.clone())),
                ("cmd".into(), J::str(r.cmd.clone())),
                ("verdict".into(), J::str(r.verdict.label())),
                (
                    "response".into(),
                    J::Arr(r.response.iter().map(|l| J::str(l.clone())).collect()),
                ),
            ])
        })
        .collect();
    let json = J::Obj(vec![
        ("client_mode".into(), J::str(run.mode.name())),
        ("server_version".into(), J::str(run.server_version.clone())),
        ("test_prefix".into(), J::str(TEST_PREFIX)),
        ("captured_at".into(), J::num(run.captured_at as f64)),
        ("records".into(), J::Arr(records)),
        (
            "failures".into(),
            J::Arr(run.failures.iter().map(|f| J::str(f.clone())).collect()),
        ),
        (
            "cleanup".into(),
            J::Obj(vec![
                (
                    "deleted".into(),
                    J::Arr(
                        run.cleanup_deleted
                            .iter()
                            .map(|d| J::str(d.clone()))
                            .collect(),
                    ),
                ),
                (
                    "final_scans".into(),
                    J::Arr(
                        run.final_scans
                            .iter()
                            .map(|(what, leftovers)| {
                                J::Obj(vec![
                                    ("what".into(), J::str(what.clone())),
                                    (
                                        "leftovers".into(),
                                        J::Arr(
                                            leftovers.iter().map(|l| J::str(l.clone())).collect(),
                                        ),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
                ("clean".into(), J::Bool(run.clean)),
            ]),
        ),
        (
            "admin_group".into(),
            match &run.admin_group {
                Some((sgid, name)) => J::Obj(vec![
                    ("sgid".into(), J::num(*sgid as f64)),
                    ("name".into(), J::str(name.clone())),
                ]),
                None => J::Null,
            },
        ),
    ]);
    write_pretty(Path::new(REAL_CAPS_JSON), &json)
}

/// Información de una lista de permisos (local o real) para comparar.
struct ListInfo {
    count: usize,
    names: Vec<String>,
    boundaries: usize,
    notify_commands: usize,
}

fn list_info(json: &J) -> ListInfo {
    let names = json
        .get("permissions")
        .and_then(|v| v.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get("name").and_then(|n| n.as_str()))
                .map(|s| s.to_string())
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    ListInfo {
        count: names.len(),
        boundaries: json
            .get("group_boundaries")
            .and_then(|v| v.as_arr())
            .map(|a| a.len())
            .unwrap_or(0),
        notify_commands: json
            .get("notifypermissionlist_commands")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as usize,
        names,
    }
}

fn load_list(dir: &str, mode: &str) -> Option<(J, ListInfo)> {
    let path = format!("{dir}/permissionlist_1.5.6_{mode}.json");
    let text = std::fs::read_to_string(path).ok()?;
    let json = J::parse(&text).ok()?;
    let info = list_info(&json);
    Some((json, info))
}

fn normalized_set(names: &[String]) -> HashSet<String> {
    names.iter().map(|n| normalize_permsid(n)).collect()
}

/// Solo en `a` respecto de `b` (nombres normalizados).
fn only_in(a: &[String], b: &HashSet<String>) -> Vec<String> {
    a.iter()
        .filter(|n| !b.contains(&normalize_permsid(n)))
        .cloned()
        .collect()
}

/// APPENDIXA (o reemplaza) la sección «## Servidor real» en
/// docs/mode-comparison.md: versión real, cuentas por modo, diferencias
/// de conjuntos vs local, diferencias de grafía entre modos, resumen del
/// smoke y notas.
fn write_real_doc_section(captures: &[ModeCapture], run: &RealRun) -> Result<(), String> {
    let real_version = captures
        .iter()
        .find(|c| !c.server_version.is_empty())
        .map(|c| c.server_version.clone())
        .unwrap_or_else(|| run.server_version.clone());
    let slug = version_slug(&real_version);

    let mut doc = String::new();
    doc.push_str("\n## Servidor real\n\n");
    doc.push_str(
        "Tarea 0.4R: capturas en vivo del servidor REAL del usuario (perfil `principal`, \
         coordenadas en `.env`; la privilege key se consumió UNA vez en 0.3R y no aparece \
         aquí). Evidencia estructurada: `./.data/phase0/real_caps.json` y \
         `./.data/phase0/real_enrollment.json`.\n\n",
    );
    doc.push_str(&format!(
        "- Servidor real: **{real_version}** · modo ganador del enrolamiento: **{}**\n",
        run.mode.name()
    ));
    doc.push_str(&format!(
        "- Capturas: `data/live/permissionlist_{slug}_teaspeak.json` y \
         `data/live/permissionlist_{slug}_ts3.json`\n\n"
    ));

    doc.push_str("### `permissionlist`: real vs local 1.5.6\n\n");
    doc.push_str(
        "| servidor | modo | permisos | notify-permissionlist | límites group_id_end |\n\
         |---|---|---|---|---|\n",
    );
    let mut rows: Vec<(String, String, ListInfo)> = Vec::new();
    for mc in captures {
        if let Some(cap) = &mc.capture {
            rows.push((
                "real".into(),
                mc.mode.name().into(),
                ListInfo {
                    count: cap.perms.len(),
                    names: cap.perms.iter().map(|p| p.name.clone()).collect(),
                    boundaries: cap.boundaries.len(),
                    notify_commands: cap.notify_count,
                },
            ));
        }
    }
    for mode in ["teaspeak", "ts3"] {
        if let Some((_, info)) = load_list(LOCAL_LIST_DIR, mode) {
            rows.push((
                "local 1.5.6".into(),
                mode.into(),
                ListInfo {
                    count: info.count,
                    names: info.names,
                    boundaries: info.boundaries,
                    notify_commands: info.notify_commands,
                },
            ));
        }
    }
    for (server, mode, info) in &rows {
        doc.push_str(&format!(
            "| {server} | {mode} | {} | {} | {} |\n",
            info.count, info.notify_commands, info.boundaries
        ));
    }
    doc.push('\n');

    // Diferencias de conjuntos (nombres normalizados) y de grafía.
    doc.push_str("### Diferencias de conjuntos (nombres normalizados U+0332)\n\n");
    for mode in ["teaspeak", "ts3"] {
        let real = captures
            .iter()
            .find(|c| c.mode.name() == mode && c.capture.is_some());
        let local = load_list(LOCAL_LIST_DIR, mode).map(|(_, i)| i);
        match (real, local) {
            (Some(mc), Some(local)) => {
                let cap = mc.capture.as_ref().expect("filtrado por capture.is_some()");
                let local_set = normalized_set(&local.names);
                let only_real = only_in(
                    &cap.perms.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                    &local_set,
                );
                let real_set =
                    normalized_set(&cap.perms.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
                let only_local = only_in(&local.names, &real_set);
                if only_real.is_empty() && only_local.is_empty() {
                    doc.push_str(&format!(
                        "- real ({mode}) vs local ({mode}): **0 diferencias** ({} = {})\n",
                        cap.perms.len(),
                        local.count
                    ));
                } else {
                    doc.push_str(&format!(
                        "- real ({mode}) vs local ({mode}): **{} solo en el real, {} solo \
                         en el local**\n",
                        only_real.len(),
                        only_local.len()
                    ));
                    for n in only_real.iter().take(30) {
                        doc.push_str(&format!("  - solo real: `{n}`\n"));
                    }
                    for n in only_local.iter().take(30) {
                        doc.push_str(&format!("  - solo local: `{n}`\n"));
                    }
                }
            }
            (Some(_), None) => {
                doc.push_str(&format!(
                    "- real ({mode}): sin captura local 1.5.6 para comparar\n"
                ));
            }
            _ => {}
        }
    }
    // Grafía entre los dos modos del real (U+0332 en ts3: evidencia local).
    let t = captures
        .iter()
        .find(|c| c.mode == ClientMode::Teaspeak && c.capture.is_some())
        .and_then(|c| c.capture.as_ref());
    let s = captures
        .iter()
        .find(|c| c.mode == ClientMode::Ts3 && c.capture.is_some())
        .and_then(|c| c.capture.as_ref());
    if let (Some(t), Some(s)) = (t, s) {
        let t_names: HashSet<String> = t.perms.iter().map(|p| p.name.clone()).collect();
        let spelling: Vec<String> = s
            .perms
            .iter()
            .map(|p| p.name.clone())
            .filter(|n| !t_names.contains(n))
            .collect();
        doc.push_str(&format!(
            "- grafía entre modos del real: **{}** nombres de `ts3` difieren crudos de \
             `teaspeak` (en el local son 43, por el U+0332 de `permission_mapping.txt`)\n",
            spelling.len()
        ));
        if !spelling.is_empty() {
            for n in spelling.iter().take(5) {
                doc.push_str(&format!("  - `{} → {}`\n", n.replace('\u{0332}', ""), n));
            }
        }
        // ¿Los exclusivos existen en el real?
        let t_set = normalized_set(&t.perms.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
        let present: Vec<&str> = TEASPEAK_EXCLUSIVE
            .iter()
            .filter(|p| t_set.contains(**p))
            .copied()
            .collect();
        doc.push_str(&format!(
            "- permisos exclusivos de TeaSpeak presentes en el real: {} de 5 ({})\n",
            present.len(),
            present.join(", ")
        ));
    }
    doc.push('\n');

    // Smoke de escritura.
    doc.push_str(&format!(
        "### Escrituras del smoke `{TEST_PREFIX}` (0.4R, guard activo)\n\n"
    ));
    doc.push_str("| paso | veredicto |\n|---|---|\n");
    for r in &run.records {
        doc.push_str(&format!(
            "| {} | {} |\n",
            r.label.replace('|', "\\|"),
            r.verdict.label().replace('|', "\\|")
        ));
    }
    doc.push('\n');
    let read_backs: Vec<&CmdRecord> = run
        .records
        .iter()
        .filter(|r| r.label.contains("read-back"))
        .collect();
    for r in read_backs {
        doc.push_str(&format!("**{}**:\n\n```text\n", r.label));
        for line in r.response.iter().take(8) {
            doc.push_str(line);
            doc.push('\n');
        }
        doc.push_str("```\n\n");
    }

    // Limpieza + enrolamiento vivo.
    doc.push_str("### Limpieza y enrolamiento\n\n");
    for (what, leftovers) in &run.final_scans {
        doc.push_str(&format!(
            "- `{what}` → **{}** entidades `{TEST_PREFIX}` restantes\n",
            leftovers.len()
        ));
    }
    doc.push_str(&format!(
        "- entidades `[mcp-test]` borradas en el barrido: {}\n",
        run.cleanup_deleted.len()
    ));
    match &run.admin_group {
        Some((sgid, name)) => doc.push_str(&format!(
            "- reconexión final: grupo **{name}** (sgid {sgid}) presente → el enrolamiento \
             sigue vivo\n"
        )),
        None => doc.push_str("- reconexión final: **SIN** grupo Server Admin\n"),
    }

    // Notas para Fase 1.
    doc.push_str("\n### Notas de 0.4R para Fase 1\n\n");
    let notes: Vec<String> = captures
        .iter()
        .filter(|c| c.capture.is_some())
        .map(|c| {
            let cap = c.capture.as_ref().expect("filtrado");
            format!(
                "- permid presente en el permissionlist real (modo {}): **{}**",
                c.mode.name(),
                cap.perms.iter().any(|p| p.id.is_some())
            )
        })
        .collect();
    for n in notes {
        doc.push_str(&n);
        doc.push('\n');
    }
    for c in captures.iter().filter(|c| c.failure.is_some()) {
        doc.push_str(&format!(
            "- el modo {} NO pudo conectar/capturar contra el real: {}\n",
            c.mode.name(),
            c.failure.as_ref().map(|f| f.quote()).unwrap_or_default()
        ));
    }
    doc.push_str(&format!(
        "- smoke: {} comandos, {} fallos; limpieza final: {}\n",
        run.records.len(),
        run.failures.len(),
        if run.clean {
            "cero [mcp-test]"
        } else {
            "HAY RESTOS"
        }
    ));
    doc.push('\n');

    // APPENDIXA (o reemplaza la sección de una ejecución anterior).
    let existing = std::fs::read_to_string(MODE_COMPARISON_DOC).unwrap_or_default();
    let content = match existing.find("\n## Servidor real") {
        Some(pos) => format!("{}{doc}", &existing[..pos]),
        None => format!("{existing}{doc}"),
    };
    std::fs::write(MODE_COMPARISON_DOC, content)
        .map_err(|e| format!("escribiendo {MODE_COMPARISON_DOC}: {e}"))?;
    eprintln!("[real] escrita la sección «## Servidor real» en {MODE_COMPARISON_DOC}");
    Ok(())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_slug_con_build_y_sin_build() {
        // Con build: versión + build, nunca igual al slug local «1.5.6».
        assert_eq!(
            version_slug("TeaSpeak 1.5.6 [Build: 1622030009]"),
            "1.5.6-1622030009"
        );
        assert_eq!(version_slug("TeaSpeak 1.5.7 [Build: 99]"), "1.5.7-99");
        // Sin build: sufijo -real para NO pisar las capturas locales
        // (permissionlist_1.5.6_<modo>.json).
        assert_eq!(version_slug("TeaSpeak 1.5.6"), "1.5.6-real");
        assert_eq!(version_slug("TeaSpeak 1.5.6 "), "1.5.6-real");
        // Formatos raros: sanitizado completo y con el sufijo de seguridad.
        assert_eq!(version_slug("1.5.6"), "1.5.6-real");
        assert_eq!(version_slug("TeaSpeak Beta 2"), "Beta-real");
    }

    #[test]
    fn demanded_level_extrae_el_nivel() {
        assert_eq!(
            demanded_level("The server needs an identity of level 25, please increase"),
            Some(25)
        );
        assert_eq!(demanded_level("identity of level 8"), Some(8));
        assert_eq!(demanded_level("otro error cualquiera"), None);
        assert_eq!(demanded_level(""), None);
    }

    #[test]
    fn find_admin_group_canonico_y_fallback() {
        let groups = vec![(8u64, "Guest".into()), (6, "Server Admin".into())];
        assert_eq!(find_admin_group(&groups), Some((6, "Server Admin".into())));
        // Mayúsculas/espacios no importan.
        let groups = vec![(3, "  server admin ".into())];
        assert_eq!(
            find_admin_group(&groups),
            Some((3, "  server admin ".into()))
        );
        // Sin canónico: fallback por «admin» en el nombre.
        let groups = vec![(2, "Admin del servidor".into())];
        assert_eq!(
            find_admin_group(&groups),
            Some((2, "Admin del servidor".into()))
        );
        assert_eq!(find_admin_group(&[(1u64, "Guest".to_string())]), None);
    }

    #[test]
    fn pick_exclusive_prefiere_el_primero_existente() {
        let mut real = HashSet::new();
        real.insert("b_playlist_create".to_string());
        assert_eq!(pick_exclusive(&real), "b_playlist_create");
        real.insert("b_client_music_create_temporary".to_string());
        assert_eq!(pick_exclusive(&real), "b_client_music_create_temporary");
        // Vacío: b_playlist_create igualmente (el server decidirá).
        assert_eq!(pick_exclusive(&HashSet::new()), "b_playlist_create");
    }

    #[test]
    fn fmt_groups_con_y_sin_nombre() {
        assert_eq!(fmt_groups(&[]), "[]");
        assert_eq!(fmt_groups(&[(8, "Guest".into())]), "[8 (Guest)]");
        assert_eq!(fmt_groups(&[(8, String::new())]), "[8]");
        assert_eq!(
            fmt_groups(&[(8, "Guest".into()), (6, "Server Admin".into())]),
            "[8 (Guest), 6 (Server Admin)]"
        );
    }

    #[test]
    fn only_in_normaliza_u0332() {
        let a = vec![
            "b_client_music_create_temporary".to_string(),
            "b_playlist_create".to_string(),
        ];
        // El mismo nombre con U+0332 insertado (modo ts3) NO cuenta como
        // diferencia: el conjunto `b` llega normalizado (como en la
        // comparación del doc).
        let b = normalized_set(&["b_client_̲music_create_temporary".to_string()]);
        assert_eq!(only_in(&a, &b), vec!["b_playlist_create".to_string()]);
    }
}
