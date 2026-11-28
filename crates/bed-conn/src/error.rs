//! Errores tipados del protocolo (tarea 1.2).
//!
//! `TsError` representa un error tal como lo devuelve un servidor TeaSpeak/TS3
//! (`error id=<id> msg=<msg> [failed_permid=<pid>] [extra_msg=<x>]`) más un
//! puñado de errores propios del cliente (red/aplicación/guards).
//!
//! Mapeos reales observados en `docs/capabilities.md`:
//! 2568 (permisos, con `failed_permid`), 1281 (sql empty result set),
//! 521 (too many clones, con `extra_msg`), 3857 (token use limit),
//! 1538/256 y demás ids sin variante propia → `Command`.
//!
//! El constructor canónico es [`TsError::from_parts`]: el actor de conexión
//! (tarea 1.3) parsea la línea cruda `error` con el códec y llama aquí.
//! Antes de llamarlo, el llamador DEBE comprobar [`TsError::is_ok`] (id 0 =
//! ok, no es un error). `from_parts` es pánico-libre: si se le pasa id 0
//! devuelve `Command` y dispara `debug_assert!` en builds de debug.

/// Error tipado del protocolo tal como lo devuelve un servidor TeaSpeak/TS3.
#[derive(Debug, thiserror::Error)]
pub enum TsError {
    /// 2568 — permisos insuficientes; failed_permid = permiso que falló.
    #[error("insufficient permissions (id {id}): failed_permid={failed_permid:?} — {msg}")]
    InsufficientPermissions {
        id: u32,
        failed_permid: Option<u32>,
        msg: String,
    },
    /// 1281 — "sql empty result set": consulta válida sin resultados.
    #[error("empty result (id 1281): {msg}")]
    Empty { msg: String },
    /// 521 — too many clones (límite por IP); extra_msg puede traer detalle.
    #[error("too many clones (id 521): {extra_msg:?}")]
    TooManyClones { extra_msg: Option<String> },
    /// 3857 — token/privilege key ya usada.
    #[error("token use limit reached (id 3857)")]
    TokenUseLimitReached,
    /// 1538 y demás errores con id conocido pero sin variante propia.
    #[error("command error (id {id}): {msg}")]
    Command {
        id: u32,
        msg: String,
        extra_msg: Option<String>,
    },
    /// Errores de red/aplicación propios (no vienen del server).
    #[error("timeout waiting for response")]
    Timeout,
    #[error("disconnected")]
    Disconnected,
    /// Comando no soportado por este servidor (p. ej. id 256 command not found).
    #[error("unsupported by this server: {0}")]
    Unsupported(String),
    /// Bloqueado por una regla de protección G1–G5 del propio Bot Edicion.
    #[error("blocked by guard {rule}: {reason}")]
    Blocked { rule: String, reason: String },
}

impl TsError {
    /// Mapeo canónico id → variante, usado por el actor de conexión (1.3)
    /// tras parsear la línea cruda `error`.
    ///
    /// 2568→`InsufficientPermissions` (conserva `failed_permid`),
    /// 1281→`Empty`, 521→`TooManyClones` (conserva `extra_msg`),
    /// 3857→`TokenUseLimitReached`, cualquier otro→`Command`.
    ///
    /// Id 0 NO es un error: el llamador debe comprobar [`TsError::is_ok`]
    /// antes. Para seguir pánico-libre, id 0 aquí devuelve `Command`
    /// (con `debug_assert!` que salta en builds de debug).
    pub fn from_parts(
        id: u32,
        msg: &str,
        failed_permid: Option<u32>,
        extra_msg: Option<String>,
    ) -> TsError {
        debug_assert!(id != 0, "from_parts called with id 0; check is_ok first");
        match id {
            2568 => TsError::InsufficientPermissions {
                id,
                failed_permid,
                msg: msg.to_owned(),
            },
            1281 => TsError::Empty {
                msg: msg.to_owned(),
            },
            521 => TsError::TooManyClones { extra_msg },
            3857 => TsError::TokenUseLimitReached,
            _ => TsError::Command {
                id,
                msg: msg.to_owned(),
                extra_msg,
            },
        }
    }

    /// `true` si el id significa "ok" (id == 0). Llamar SIEMPRE antes de
    /// [`TsError::from_parts`]; id 0 no produce variante de error.
    pub fn is_ok(id: u32) -> bool {
        id == 0
    }

    /// Id de error del servidor si este error vino de una línea `error`
    /// del protocolo; `None` para errores propios del cliente
    /// (`Timeout`/`Disconnected`/`Blocked`) y para `Unsupported`, que suele
    /// envolver un id 256 (`command not found`) pero no conserva el id.
    pub fn raw_id(&self) -> Option<u32> {
        match self {
            TsError::InsufficientPermissions { id, .. } => Some(*id),
            TsError::Empty { .. } => Some(1281),
            TsError::TooManyClones { .. } => Some(521),
            TsError::TokenUseLimitReached => Some(3857),
            TsError::Command { id, .. } => Some(*id),
            TsError::Timeout
            | TsError::Disconnected
            | TsError::Unsupported(_)
            | TsError::Blocked { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::TsError;

    // Línea real: error id=2568 msg=insufficient\sclient\spermissions failed_permid=83
    #[test]
    fn from_parts_2568_with_failed_permid() {
        let e = TsError::from_parts(2568, "insufficient client permissions", Some(83), None);
        assert!(matches!(
            e,
            TsError::InsufficientPermissions {
                failed_permid: Some(83),
                ..
            }
        ));
        assert_eq!(e.raw_id(), Some(2568));
        assert!(e.to_string().contains("2568"));
    }

    // 2568 sin failed_permid también ocurre (el campo es opcional en la línea).
    #[test]
    fn from_parts_2568_without_failed_permid() {
        let e = TsError::from_parts(2568, "insufficient client permissions", None, None);
        assert!(matches!(
            e,
            TsError::InsufficientPermissions {
                failed_permid: None,
                ..
            }
        ));
        assert_eq!(e.raw_id(), Some(2568));
    }

    // Línea real: error id=1281 msg=sql\sempty\sresult\sset
    #[test]
    fn from_parts_1281_empty() {
        let e = TsError::from_parts(1281, "sql empty result set", None, None);
        assert!(matches!(e, TsError::Empty { ref msg } if msg == "sql empty result set"));
        assert_eq!(e.raw_id(), Some(1281));
        assert!(e.to_string().contains("1281"));
    }

    // Línea real: error id=521 msg=too\smany\sclones\salready\sconnected extra_msg=too\smany\sclones\sconnected\s(ip)
    #[test]
    fn from_parts_521_with_extra_msg() {
        let e = TsError::from_parts(
            521,
            "too many clones already connected",
            None,
            Some("too many clones connected (ip)".to_owned()),
        );
        assert!(matches!(e, TsError::TooManyClones { ref extra_msg }
            if extra_msg.as_deref() == Some("too many clones connected (ip)")));
        assert_eq!(e.raw_id(), Some(521));
        assert!(e.to_string().contains("521"));
    }

    // 521 también llega sin extra_msg.
    #[test]
    fn from_parts_521_without_extra_msg() {
        let e = TsError::from_parts(521, "too many clones already connected", None, None);
        assert!(matches!(e, TsError::TooManyClones { extra_msg: None }));
        assert_eq!(e.raw_id(), Some(521));
    }

    // Reúso de privilege key → error id=3857 ("token has reached its use limit").
    #[test]
    fn from_parts_3857_token_use_limit() {
        let e = TsError::from_parts(3857, "token has reached its use limit", None, None);
        assert!(matches!(e, TsError::TokenUseLimitReached));
        assert_eq!(e.raw_id(), Some(3857));
        assert!(e.to_string().contains("3857"));
    }

    // 1538 tiene id conocido pero sin variante propia → Command (conserva extra_msg).
    // Línea real: error id=1538 msg=invalid\sparameter extra_msg=action_type
    #[test]
    fn from_parts_1538_falls_back_to_command() {
        let e = TsError::from_parts(
            1538,
            "invalid parameter",
            None,
            Some("action_type".to_owned()),
        );
        assert!(matches!(e, TsError::Command { id: 1538, ref extra_msg, .. }
            if extra_msg.as_deref() == Some("action_type")));
        assert_eq!(e.raw_id(), Some(1538));
        assert!(e.to_string().contains("1538"));
    }

    // 256 (command not found) también cae en Command.
    #[test]
    fn from_parts_256_command_not_found() {
        let e = TsError::from_parts(256, "command not found", None, None);
        assert!(
            matches!(e, TsError::Command { id: 256, ref msg, extra_msg: None }
            if msg == "command not found")
        );
        assert_eq!(e.raw_id(), Some(256));
        assert!(e.to_string().contains("256"));
    }

    // Id desconocido (9999): sin pánico, cae en Command.
    #[test]
    fn from_parts_unknown_id_no_panic() {
        let e = TsError::from_parts(9999, "mystery failure", None, None);
        assert!(matches!(e, TsError::Command { id: 9999, .. }));
        assert_eq!(e.raw_id(), Some(9999));
        assert!(e.to_string().contains("9999"));
    }

    // Display de 2568 muestra el id y el failed_permid.
    #[test]
    fn display_2568_contains_id_and_permid() {
        let e = TsError::from_parts(2568, "insufficient client permissions", Some(175), None);
        let s = e.to_string();
        assert!(s.contains("2568"));
        assert!(s.contains("175"));
    }

    // Blocked conserva regla y razón, y no es un error del servidor.
    #[test]
    fn blocked_has_rule_and_reason() {
        let e = TsError::Blocked {
            rule: "G1".to_owned(),
            reason: "cannot delete default channel".to_owned(),
        };
        let s = e.to_string();
        assert!(s.contains("G1"));
        assert!(s.contains("cannot delete default channel"));
        assert_eq!(e.raw_id(), None);
    }

    // is_ok: solo id 0 es ok.
    #[test]
    fn is_ok_only_for_zero() {
        assert!(TsError::is_ok(0));
        assert!(!TsError::is_ok(2568));
        assert!(!TsError::is_ok(1));
    }

    // Errores propios del cliente no traen id de servidor.
    #[test]
    fn client_side_errors_have_no_raw_id() {
        assert_eq!(TsError::Timeout.raw_id(), None);
        assert_eq!(TsError::Disconnected.raw_id(), None);
        assert_eq!(
            TsError::Unsupported("servergrouppermlist".to_owned()).raw_id(),
            None
        );
    }

    // Id 0 no es un error: en release from_parts es pánico-libre y devuelve
    // Command; en debug el debug_assert! salta para pillar llamadores que no
    // comprobaron is_ok antes.
    #[cfg(debug_assertions)]
    #[test]
    fn from_parts_zero_trips_debug_assert() {
        let result = std::panic::catch_unwind(|| TsError::from_parts(0, "ok", None, None));
        assert!(result.is_err());
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn from_parts_zero_is_panic_free() {
        let e = TsError::from_parts(0, "ok", None, None);
        assert!(matches!(e, TsError::Command { id: 0, .. }));
        assert_eq!(e.raw_id(), Some(0));
    }
}
