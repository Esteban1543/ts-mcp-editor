//! Gestor de probes (tarea 4.1 del plan, Fase 4): clientes reales
//! `Bot Edicion (TESTER-n)` con identidades desechables que la IA usa para
//! PROBAR permisos, con limpieza garantizada y barrido de huérfanas.
//!
//! # Contrato para 4.2/4.3 (acciones y escenarios)
//!
//! * [`ProbeManager::spawn`] crea un [`Probe`]: identidad temporal nueva
//!   ([`bed_conn::identity::create`]), conexión invitada por el actor
//!   (hwid único por intento — default de 1.3), registro en memoria y en
//!   `probes_state.json` ANTES de cualquier acción visible en el server.
//! * El probe ejecuta comandos crudos por SU PROPIA conexión
//!   ([`Probe::exec`], devuelve [`Part`] — las acciones de 4.2 se construyen
//!   encima) y recibe grupos vía el admin ([`Probe::assign_groups`]).
//! * Los canales que un probe crea se siguen con
//!   [`ProbeManager::track_channel`] para que la limpieza los borre; los
//!   grupos scratch del runner de escenarios con
//!   [`ProbeManager::track_scratch_group`] (el barrido los elimina con
//!   force=1 si el proceso muere antes).
//! * [`Probe::cleanup`] / [`ProbeManager::cleanup`] / [`ProbeManager::sweep_orphans`]
//!   garantizan que no quede nada: conexión, canales seguidos, membresías
//!   (asignadas Y las reales del cldbid — red de seguridad F0 0.7) y fila
//!   de DB.
//!
//! # Reparto de archivos (diseño para poder probarlo)
//!
//! * [`state`] — libro contable PURO (sin conexiones): archivo de estado
//!   (escritura atómica, corrupto → vacío + error), registro vivo
//!   `Mutex<HashMap<uid, ProbeRecord>>` y plan del barrido (archivo −
//!   registro). Probado a fondo en unit con `FakeServer`/tempdir.
//! * [`manager`] — compone el libro con la FÁBRICA de conexiones
//!   ([`ProbeConnFactory`], inyectable) y la API de admin [`GuardedApi`]:
//!   spawn, asignación de grupos (G4), limpieza y barrido. Las partes que
//!   exigen conexión real van a los tests live (`tests/probe_live.rs`).
//!
//! # Orden de limpieza (documentado; la operación es IDEMPOTENTE)
//!
//! 1. Desconectar la conexión del probe — libera YA el slot de clones del
//!    server (hallazgo K2 de la Fase 0).
//! 2. Borrar los canales seguidos, HIJOS PRIMERO (profundidad calculada con
//!    `admin.channels()`; `force=true`). Un canal ya borrado (768) es un
//!    éxito con nota.
//! 3. Quitar la membresía de CADA grupo de server asignado al probe
//!    (`assigned_groups` del registro; `servergroupdelclient` por cldbid,
//!    best-effort por grupo) MÁS los grupos REALES del cldbid leídos con la
//!    admin (`servergroupsbyclientid` — RED DE SEGURIDAD, F0 0.7: cubre las
//!    membresías asignadas por la API que nadie siguió). ANTES del paso 4
//!    porque en el server REAL `clientdbdelete` NO arrastra las filas de
//!    membresía (e2e Fase 7: una membresía zombi deja el grupo "no vacío"
//!    para `servergroupdel` —4867— SIN miembros visibles en
//!    `servergroupclientlist`).
//! 4. `clientdbdelete` del cldbid del probe POR CLDBID (G4: JAMÁS por
//!    nickname). cldbid ya borrado (512) = éxito con nota; cldbid 0 (nunca
//!    llegó a conectar) = no-op.
//!
//! Una segunda pasada sobre un probe ya limpio devuelve `Ok` sin efectos.
//!
//! # G4 (regla fija del plan §5)
//!
//! [`check_g4`] — función PURA — rechaza TODO sgid protegido ANTES de tocar
//! la API de admin: los probes NUNCA reciben grupos protegidos. La
//! `GuardedApi` también lo bloquearía (G2) si el editor fuera miembro; el
//! gestor lo rechaza ANTES con el error [`ProbeError::Guard4`] claro.
//!
//! # Estado persistente e higiene ante panic/crash
//!
//! `probes_state.json` ([`ProbeState`]) se reescribe de forma atómica en
//! cada mutación. `spawn` registra ANTES de conectar: si el proceso muere a
//! mitad, la entrada queda en el archivo y
//! [`ProbeManager::sweep_orphans`] la limpia en la pasada siguiente
//! (archivo − registro vivo = huérfanas).

pub mod actions;
pub mod manager;
pub mod scenario;
pub mod state;

pub use manager::{Probe, ProbeBridge, ProbeConnFactory, ProbeManager, RealConnFactory};
pub use state::{ProbeRecord, ProbeState};

use std::path::PathBuf;
use std::time::Duration;

use crate::api::ApiError;
use crate::guards::GuardConfig;
use bed_conn::connection::ClientMode;

/// Límite de nickname del server: 30 caracteres.
pub const MAX_NICKNAME_CHARS: usize = 30;
/// Overhead fijo del formato `(TESTER-…)` del D9: `" (TESTER-"` + `")"`.
const TESTER_OVERHEAD_CHARS: usize = 10;

/// Parámetros del gestor de probes (uno por perfil conectado).
///
/// `ProbeParams::new` trae los defaults del perfil (D8/D9: rate 4 cmd/s,
/// concurrencia 3 = `probe_concurrency`, plazo de comando 15 s, modo
/// `Auto`); `state_path` conviene apuntarlo al directorio de datos del
/// perfil (`/data/profiles/<p>/probes_state.json`).
#[derive(Clone, Debug)]
pub struct ProbeParams {
    /// Dirección del server (`"teaspeak:9987"`).
    pub address: String,
    /// Prefijo D9 (`"Bot Edicion"` → nick `"Bot Edicion (TESTER-n)"`).
    /// NUNCA se trunca: el recorte de longitud se aplica al sufijo.
    pub nickname_prefix: String,
    /// Modo de handshake del perfil (D4).
    pub client_mode: ClientMode,
    /// Rate del limiter de la conexión del probe.
    pub rate_limit_cmds_per_sec: u32,
    /// Probes simultáneos (permits del semáforo; mínimo 1).
    pub concurrency: u32,
    /// Ruta de `probes_state.json`.
    pub state_path: PathBuf,
    /// Plazo de respuesta de cada comando.
    pub command_timeout: Duration,
}

impl ProbeParams {
    /// Defaults del perfil (ver la doc del tipo).
    #[must_use]
    pub fn new(address: impl Into<String>, nickname_prefix: impl Into<String>) -> Self {
        Self {
            address: address.into(),
            nickname_prefix: nickname_prefix.into(),
            client_mode: ClientMode::Auto,
            rate_limit_cmds_per_sec: 4,
            concurrency: 3,
            state_path: PathBuf::from("probes_state.json"),
            command_timeout: Duration::from_secs(15),
        }
    }
}

/// Nickname de un probe (D9): `"{prefix} (TESTER-{suffix})"`. El server
/// limita el nickname a [`MAX_NICKNAME_CHARS`] caracteres: se recorta el
/// SUFIJO (por caracteres, no bytes), JAMÁS el prefijo.
#[must_use]
pub fn tester_nickname(prefix: &str, suffix: &str) -> String {
    let allowed = MAX_NICKNAME_CHARS
        .saturating_sub(prefix.chars().count())
        .saturating_sub(TESTER_OVERHEAD_CHARS);
    let truncated: String = suffix.chars().take(allowed).collect();
    format!("{prefix} (TESTER-{truncated})")
}

/// G4 (función pura): ¿algún sgid de la lista es un grupo protegido? Los
/// probes NUNCA reciben grupos protegidos; el rechazo es ANTES de tocar la
/// API de admin, con [`ProbeError::Guard4`].
///
/// # Errors
///
/// [`ProbeError::Guard4`] con el PRIMER sgid protegido de la lista.
pub fn check_g4(config: &GuardConfig, sgids: &[u32]) -> Result<(), ProbeError> {
    for sgid in sgids {
        if config.protects_group(*sgid) {
            return Err(ProbeError::Guard4 { sgid: *sgid });
        }
    }
    Ok(())
}

/// Error del gestor de probes.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// Error de la API de admin (guards G1–G5 incluidos) o veredicto crudo
    /// de una conexión de probe ([`crate::api::ApiError`] envuelve el
    /// `TsError` del cable con ids reales).
    #[error(transparent)]
    Api(#[from] ApiError),
    /// La conexión del probe no se pudo establecer (causa del actor 1.3:
    /// rechazos del server con id+msg; sin material de identidad).
    #[error("probe connection failed: {0}")]
    Connect(String),
    /// Libro contable: archivo ilegible/corrupto, uid desconocido, escritura
    /// fallida…
    #[error("probe state error: {0}")]
    State(String),
    /// G4: los probes jamás reciben grupos protegidos.
    #[error(
        "probe cannot receive protected server group sgid {sgid} \
         (G4: probes never receive protected groups — they may only be \
         granted test groups)"
    )]
    Guard4 {
        /// El sgid protegido rechazado.
        sgid: u32,
    },
}

/// Vista plana de un probe vivo ([`ProbeManager::live_probes`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeInfo {
    /// uid base64 de la identidad desechable del probe (G4: la clave para
    /// limpiar, nunca el nickname).
    pub uid: String,
    /// Nickname con que entró (`"{prefix} (TESTER-{suffix})"`).
    pub nickname: String,
    /// clid propio según el Book de su conexión (`None` si aún no entró en
    /// la vista o ya se desconectó).
    pub clid: Option<u32>,
    /// cldbid en la base de clientes (0 = aún sin resolver).
    pub cldbid: u32,
    /// Canales que este probe creó y están seguidos para el cleanup.
    pub created_channels: Vec<u32>,
}

/// Resultado de [`ProbeManager::sweep_orphans`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Huérfanas eliminadas por completo (entrada fuera del archivo);
    /// incluye los grupos scratch barridos con force=1.
    pub swept: usize,
    /// Fallos por huérfana (`uid: causa` / `scratch group N: causa`), más
    /// el aviso si el archivo de estado estaba corrupto (se trató como
    /// vacío; no entra en pánico).
    pub errors: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Formato D9 exacto con un sufijo corto.
    #[test]
    fn tester_nickname_format() {
        assert_eq!(
            tester_nickname("Bot Edicion", "3"),
            "Bot Edicion (TESTER-3)"
        );
        assert_eq!(
            tester_nickname("Bot Edicion", "p1"),
            "Bot Edicion (TESTER-p1)"
        );
    }

    /// El recorte de 30 caracteres se aplica al SUFIJO; el prefijo y el
    /// formato `" (TESTER-"` … `")"` quedan intactos.
    #[test]
    fn tester_nickname_truncates_suffix_never_prefix() {
        let long_suffix = "x".repeat(50);
        let nick = tester_nickname("Bot Edicion", &long_suffix);
        assert_eq!(nick.chars().count(), MAX_NICKNAME_CHARS);
        assert!(
            nick.starts_with("Bot Edicion (TESTER-"),
            "prefijo intacto: {nick}"
        );
        assert!(nick.ends_with(')'));
        // Longitud permitida del sufijo: 30 − prefijo − overhead.
        assert_eq!(nick.matches('x').count(), 9, "sufijo recortado a 9: {nick}");

        // Prefijo más largo: el sufijo se reduce aún más (sin truncar el
        // prefijo jamás).
        let nick = tester_nickname("Prefijo Largo Ñ", &long_suffix);
        assert!(nick.starts_with("Prefijo Largo Ñ (TESTER-"), "got {nick}");
        assert!(nick.chars().count() <= MAX_NICKNAME_CHARS);

        // Sufijo multibyte: el recorte es por caracteres (no parte un UTF-8).
        let nick = tester_nickname("Bot", "ññññññññññññññññññññ");
        assert!(nick.chars().count() <= MAX_NICKNAME_CHARS);
        assert!(nick.ends_with(')'), "corte limpio por caracteres: {nick}");
    }

    /// G4: bloquea el sgid protegido (el PRIMERO de la lista) y deja pasar
    /// grupos normales o listas vacías.
    #[test]
    fn check_g4_blocks_protected_and_allows_others() {
        let config = GuardConfig {
            protected_server_groups: vec![9],
            ..GuardConfig::default()
        };
        assert!(check_g4(&config, &[]).is_ok());
        assert!(check_g4(&config, &[10, 11]).is_ok());
        let err = check_g4(&config, &[10, 9, 11]).expect_err("9 es protegido");
        assert!(matches!(err, ProbeError::Guard4 { sgid: 9 }), "got {err:?}");
        // El mensaje explica la regla (legible para la IA, D10).
        let rendered = err.to_string();
        assert!(rendered.contains("G4"), "got: {rendered}");
        assert!(rendered.contains("protected"), "got: {rendered}");
        assert!(rendered.contains("9"), "nombrar el sgid: {rendered}");
    }
}
