//! Matriz de capacidades del servidor TeaSpeak 1.5.6 local (tarea 0.4).
//!
//! `--mode caps` ejecuta la matriz del plan contra el fixture local con la
//! identidad YA enrolada como Server Admin (tarea 0.3) y escribe:
//!
//! * `./.data/phase0/caps_<modo>.json` — evidencia estructurada de esta
//!   ejecución (comandos, respuestas crudas REDACTADAS, veredictos);
//! * `data/live/permissionlist_1.5.6_<modo>.json` — la lista de permisos
//!   completa capturada en vivo en este modo de cliente;
//! * `docs/capabilities.md` y `docs/mode-comparison.md` — regenerados a
//!   partir de TODOS los `caps_*.json` disponibles (teaspeak + ts3);
//! * `crates/bed-conn/tests/fixtures/*.txt` — fixtures crudos por familia.
//!
//! DISCIPLINA (dura, siembra las reglas de test del proyecto): toda
//! entidad creada lleva el prefijo `[mcp-test]`; el [`CapsGuard`] rechaza
//! en código cualquier comando de escritura que no cumpla (ver
//! [`guard`]). Al final se borra TODO `[mcp-test]` y se VERIFICA con
//! listados frescos que quede cero.
//!
//! Antiflood (J) y límite por IP (K) solo en modo de cliente `teaspeak`
//! (matriz 0.4). El resto de la matriz (A–I, L) corre en ambos modos.

pub(crate) mod guard;
pub(crate) mod json;
pub(crate) mod matrix;
pub(crate) mod redact;
pub(crate) mod report;
pub(crate) mod session;

use std::time::Duration;

use crate::Args;

/// Prefijo obligatorio de toda entidad creada por la matriz (disciplina).
pub(crate) const TEST_PREFIX: &str = "[mcp-test]";

/// Espera máxima de la respuesta (`error id=…` / notify) de un comando.
pub(crate) const CMD_TIMEOUT: Duration = Duration::from_secs(15);
/// `permissionlist` son cientos de notifies: plazo holgado.
pub(crate) const LONG_TIMEOUT: Duration = Duration::from_secs(90);

/// Resultado de un comando de la matriz.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// `error id=0 msg=ok`.
    Ok,
    /// `error id=… msg=…` (con `failed_permid` si vino).
    Error {
        id: u64,
        /// Nombre del variante `TsError` si la respuesta llegó correlada
        /// por return_code (solo entonces lo sabe la librería).
        name: Option<String>,
        msg: Option<String>,
        extra: Option<String>,
        failed_permid: Option<u32>,
    },
    /// Sin respuesta dentro del plazo.
    Timeout,
}

impl Verdict {
    pub(crate) fn is_ok(&self) -> bool {
        matches!(self, Self::Ok)
    }

    /// `error id=256` (0x0100, command not found): la matriz lo reporta
    /// como UNSUPPORTED (evidencia: `channellist` → error id=256).
    pub(crate) fn is_unsupported(&self) -> bool {
        matches!(self, Self::Error { id: 256, .. })
    }

    /// Etiqueta corta para logs y docs.
    pub(crate) fn label(&self) -> String {
        match self {
            Self::Ok => "OK".into(),
            Self::Timeout => "TIMEOUT".into(),
            Self::Error {
                id,
                msg,
                failed_permid,
                ..
            } => {
                if self.is_unsupported() {
                    return "UNSUPPORTED".into();
                }
                let perm = failed_permid
                    .map(|p| format!(" failed_permid={p}"))
                    .unwrap_or_default();
                let msg = msg
                    .as_ref()
                    .map(|m| format!(" msg={m:?}"))
                    .unwrap_or_default();
                format!("ERROR({id}){perm}{msg}")
            }
        }
    }
}

/// Un comando ejecutado y su evidencia (para docs y caps_<modo>.json).
#[derive(Clone, Debug)]
pub(crate) struct CmdRecord {
    /// Familia de la matriz (p. ej. `A. Channels`).
    pub(crate) family: &'static str,
    /// Etiqueta humana del paso.
    pub(crate) label: String,
    /// Comando exacto enviado (renderizado, REDACTADO).
    pub(crate) cmd: String,
    /// Veredicto.
    pub(crate) verdict: Verdict,
    /// Líneas crudas recibidas entre el envío y la respuesta (REDACTADAS).
    pub(crate) response: Vec<String>,
    /// Notas/quirks del paso.
    pub(crate) notes: Vec<String>,
}

/// Captura de `permissionlist` (familia D).
#[derive(Clone, Debug, Default)]
pub(crate) struct PermissionListCapture {
    /// Líneas `notifypermissionlist` crudas, en orden.
    pub(crate) lines: Vec<String>,
    /// Valores `group_id_end` en orden de llegada.
    pub(crate) boundaries: Vec<u64>,
    /// Entradas de permiso en orden de llegada.
    pub(crate) perms: Vec<PermEntry>,
    /// Número de notify-permisos de la respuesta (evidencia de paginación).
    pub(crate) notify_count: usize,
}

/// Parsea las líneas `notifypermissionlist` de la respuesta de un
/// `permissionlist`: entradas de permiso (`permname`/`permid`/`permdesc`)
/// y límites de categoría (`group_id_end`), en orden de llegada. Lo usan
/// la matriz local (familia D de 0.4) y las capturas del servidor real
/// (tarea 0.4R), sobre la cinta cruda de la sesión.
pub(crate) fn parse_permissionlist(raw_in: &[String]) -> PermissionListCapture {
    let mut capture = PermissionListCapture::default();
    for line in raw_in {
        if !line.starts_with("notifypermissionlist") {
            continue;
        }
        capture.lines.push(line.clone());
        capture.notify_count += 1;
        let (_name, parser) = tsproto_packets::commands::CommandParser::new(line.as_bytes());
        let mut cur: Vec<(String, String)> = Vec::new();
        let flush = |cur: &mut Vec<(String, String)>, capture: &mut PermissionListCapture| {
            if cur.is_empty() {
                return;
            }
            let get = |k: &str| cur.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            if let Some(b) = get("group_id_end").and_then(|v| v.parse().ok()) {
                capture.boundaries.push(b);
            } else {
                let entry = PermEntry {
                    name: get("permname").unwrap_or_default(),
                    id: get("permid").and_then(|v| v.parse().ok()),
                    description: get("permdesc").unwrap_or_default(),
                };
                if !entry.name.is_empty() {
                    capture.perms.push(entry);
                }
            }
            cur.clear();
        };
        for item in parser {
            match item {
                tsproto_packets::commands::CommandItem::NextCommand => {
                    flush(&mut cur, &mut capture);
                }
                tsproto_packets::commands::CommandItem::Argument(arg) => {
                    if let Ok(v) = arg.value().get_str() {
                        cur.push((
                            String::from_utf8_lossy(arg.name()).into_owned(),
                            v.into_owned(),
                        ));
                    }
                }
            }
        }
        flush(&mut cur, &mut capture);
    }
    capture
}

/// Una entrada de `permissionlist`.
#[derive(Clone, Debug)]
pub(crate) struct PermEntry {
    pub(crate) name: String,
    /// `permid` si el server lo manda (TeaSpeak 1.5.6: se captura en vivo).
    pub(crate) id: Option<u64>,
    pub(crate) description: String,
}

/// Medición del antiflood (familia J).
#[derive(Clone, Debug, Default)]
pub(crate) struct AntifloodReport {
    /// Rol de la conexión que se saturó (`admin` o `guest`).
    pub(crate) role: String,
    /// Tasa alcanzada (cmd/s) en el momento del primer error (o la última
    /// fase si no hubo error).
    pub(crate) rate_reached: f64,
    /// Comandos enviados en total.
    pub(crate) commands_sent: usize,
    /// Primer error (id + msg) si lo hubo.
    pub(crate) first_error: Option<Verdict>,
    /// Línea `error` cruda del primer error (redacted).
    pub(crate) error_line: Option<String>,
    /// ¿La conexión murió (desconexión/stream cerrado) o solo se rechazó
    /// el comando?
    pub(crate) connection_killed: bool,
    /// ¿La conexión seguía viva tras esperar la recuperación?
    pub(crate) recovered: Option<bool>,
    /// Ajustes antiflood leídos de `serverinfo` (valor crudo).
    pub(crate) server_settings: Vec<(String, String)>,
    /// Fases ejecutadas (tasa, enviados) para la evidencia.
    pub(crate) phases: Vec<(f64, usize)>,
}

/// Medición del límite de conexiones por IP (familia K).
#[derive(Clone, Debug, Default)]
pub(crate) struct IpLimitReport {
    /// Conexiones simultáneas que se abrieron con éxito (fase secuencial).
    pub(crate) sequential_ok: usize,
    /// Intentos secuenciales en total.
    pub(crate) sequential_tries: usize,
    /// Conexiones de la fase burst (concurrente) que se abrieron con éxito.
    pub(crate) burst_ok: usize,
    /// Intentos burst en total (0 si la fase no se ejecutó).
    pub(crate) burst_tries: usize,
    /// Error exacto del primer rechazo: (id, msg, línea cruda redactada).
    pub(crate) rejection: Option<(u64, String, String)>,
    /// Notas.
    pub(crate) notes: Vec<String>,
}

/// Todo lo capturado en una ejecución `--mode caps` (un modo de cliente).
pub(crate) struct CapsRun {
    /// Modo de cliente (handshake) de esta ejecución.
    pub(crate) client_mode: crate::ClientMode,
    /// Versión del server tal cual el Book.
    pub(crate) server_version: String,
    /// Burst crudo de la conexión admin (initserver, channellist…).
    pub(crate) connect_burst: Vec<String>,
    /// Registros por comando (familias A–I, L).
    pub(crate) records: Vec<CmdRecord>,
    /// Familia D.
    pub(crate) permissionlist: PermissionListCapture,
    /// Familia J (solo teaspeak).
    pub(crate) antiflood: Option<AntifloodReport>,
    /// Familia K (solo teaspeak).
    pub(crate) ip_limit: Option<IpLimitReport>,
    /// Informe de la limpieza + verificación final.
    pub(crate) cleanup: CleanupReport,
    /// Momento de la captura (unix).
    pub(crate) captured_at: u64,
}

impl CapsRun {
    pub(crate) fn new(client_mode: crate::ClientMode, server_version: String) -> Self {
        Self {
            client_mode,
            server_version,
            connect_burst: Vec::new(),
            records: Vec::new(),
            permissionlist: PermissionListCapture::default(),
            antiflood: None,
            ip_limit: None,
            cleanup: CleanupReport::default(),
            captured_at: unix_now(),
        }
    }

    /// Registra un resultado de comando.
    pub(crate) fn push(&mut self, rec: CmdRecord) {
        let label = format!(
            "[{}] {} — {}",
            self.client_mode.name(),
            rec.family,
            rec.label
        );
        eprintln!("[caps] {label}: {} → {}", rec.cmd, rec.verdict.label());
        // Evidencia visible en stderr para veredictos no-OK (la respuesta
        // cruda completa vive en caps_<modo>.json).
        if !rec.verdict.is_ok() && !rec.response.is_empty() {
            for line in rec.response.iter().take(4) {
                eprintln!("[caps]   < {line}");
            }
        }
        // Las notas también van a stderr: son los hallazgos por familia.
        for n in rec.notes.iter().take(4) {
            eprintln!("[caps]   · {n}");
        }
        self.records.push(rec);
    }
}

/// Informe de la limpieza y verificación final.
#[derive(Clone, Debug, Default)]
pub(crate) struct CleanupReport {
    /// Entidades `[mcp-test]` borradas durante la limpieza (con tipo).
    pub(crate) deleted: Vec<String>,
    /// Escaneos finales: (listado, líneas `[mcp-test]` restantes).
    pub(crate) final_scans: Vec<(String, Vec<String>)>,
    /// ¿Cero `[mcp-test]` al final?
    pub(crate) clean: bool,
}

/// Punto de entrada de `--mode caps`.
pub(crate) async fn run_caps(args: &Args) -> Result<(), String> {
    eprintln!(
        "[caps] matriz de capacidades: address={} client-mode={}",
        args.address,
        args.client_mode.name()
    );
    matrix::run_matrix(args).await
}

pub(crate) fn unix_now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{Verdict, parse_permissionlist};

    #[test]
    fn verdict_labels() {
        assert_eq!(Verdict::Ok.label(), "OK");
        assert_eq!(Verdict::Timeout.label(), "TIMEOUT");
        let e = Verdict::Error {
            id: 2568,
            name: None,
            msg: Some("insufficient client permissions".into()),
            extra: None,
            failed_permid: Some(136),
        };
        assert_eq!(
            e.label(),
            "ERROR(2568) failed_permid=136 msg=\"insufficient client permissions\""
        );
        let unsupported = Verdict::Error {
            id: 256,
            name: None,
            msg: Some("command not found".into()),
            extra: None,
            failed_permid: None,
        };
        assert_eq!(unsupported.label(), "UNSUPPORTED");
        assert!(unsupported.is_unsupported());
        assert!(!e.is_unsupported());
        assert!(!e.is_ok());
    }

    #[test]
    fn parse_permissionlist_entradas_y_limites() {
        // Una línea con 2 límites + 2 permisos (permid presente) y otra
        // con 1 permiso sin permid: el formato de TeaSpeak 1.5.6.
        let raw = [
            "notifypermissionlist group_id_end=0|group_id_end=7|permname=b_serverinstance_help_view permid=1 permdesc=Retrieve\\sinfo|permname=b_serverinstance_version_view permid=2 permdesc=Retrieve\\sversion".to_string(),
            "notifypermissionlist permname=b_virtualserver_create permdesc=Create\\svirtual\\sservers".to_string(),
        ];
        let capture = parse_permissionlist(&raw);
        assert_eq!(capture.notify_count, 2);
        assert_eq!(capture.boundaries, vec![0, 7]);
        assert_eq!(capture.perms.len(), 3);
        assert_eq!(capture.perms[0].name, "b_serverinstance_help_view");
        assert_eq!(capture.perms[0].id, Some(1));
        assert_eq!(capture.perms[0].description, "Retrieve info");
        // Sin permid (TeaSpeak puede omitirlo): id None pero entra igual.
        assert_eq!(capture.perms[2].id, None);
        // Las líneas que no son notifypermissionlist se ignoran.
        let raw = ["error id=0 msg=ok".to_string()];
        assert!(parse_permissionlist(&raw).perms.is_empty());
    }
}
