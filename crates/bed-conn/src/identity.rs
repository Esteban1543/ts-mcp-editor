//! Identidades TS3/TeaSpeak (tarea 1.4).
//!
//! Crear, cargar/guardar (formato de exportación TS3, archivo 0600),
//! nivel de seguridad y subida (proof-of-work). Wrapper fino sobre
//! `tsclientlib::Identity` (reexportado: el resto del proyecto y la CLI
//! de Fase 1.6 usan el tipo del fork directamente).
//!
//! SEGURIDAD: ni los errores ni los logs de este módulo contienen nunca
//! material privado (clave, export string). Los errores solo llevan ruta
//! y una razón estática.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use thiserror::Error;

pub use tsclientlib::Identity;

/// Tope de cordura para [`upgrade_level`]: el proof-of-work es exponencial
/// en el nivel objetivo y por encima de 30 no termina en tiempo útil
/// (la spike 0.3R paraba en 20 por la misma razón). Para objetivos altos,
/// dejar que `tsclientlib` suba el nivel durante la conexión (tarea 1.3).
pub const MAX_UPGRADE_TARGET: u32 = 30;

/// Errores de identidad. Por diseño NINGUNA variante contiene el contenido
/// del archivo ni la export string: solo rutas y razones estáticas.
#[derive(Debug, Error)]
pub enum IdentityError {
    #[error("identity file not found: {path}")]
    NotFound { path: PathBuf },
    #[error("identity file is not valid utf-8: {path}")]
    NotUtf8 { path: PathBuf },
    #[error("malformed identity in {path}: {reason}")]
    Malformed { path: PathBuf, reason: &'static str },
    /// Sin la cadena en el mensaje: la cadena ES el material privado.
    #[error("malformed identity string: {reason}")]
    MalformedString { reason: &'static str },
    #[error("identity file {path} is not writable as expected: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("identity security level target {target} exceeds the maximum allowed {max}")]
    LevelTargetTooHigh { target: u32, max: u32 },
}

/// Crea una identidad nueva (clave P256 aleatoria + proof-of-work hasta el
/// nivel natural de `tsclientlib`, ~8).
pub fn create() -> Identity {
    Identity::create()
}

/// Nivel de seguridad actual (hash-cash del counter contra la clave pública).
pub fn security_level(identity: &Identity) -> u32 {
    u32::from(identity.level())
}

/// Sube el nivel de seguridad por proof-of-work hasta `target` y devuelve el
/// nivel ALCANZADO (puede superar `target`: un counter afortunado rinde más
/// ceros de los pedidos). Si `target` ≤ nivel actual es un no-op y devuelve
/// el nivel actual. Rechaza `target > MAX_UPGRADE_TARGET` (ver la constante).
pub fn upgrade_level(identity: &mut Identity, target: u32) -> Result<u32, IdentityError> {
    if target > MAX_UPGRADE_TARGET {
        return Err(IdentityError::LevelTargetTooHigh {
            target,
            max: MAX_UPGRADE_TARGET,
        });
    }
    if target <= security_level(identity) {
        return Ok(security_level(identity));
    }
    identity.upgrade_level(target as u8);
    Ok(security_level(identity))
}

/// Serializa al formato de exportación TS3 que usan TeaSpeak/TeamSpeak y la
/// spike: `counterV<clave ofuscada>` (mismo formato que el spike fase 0).
pub fn export_string(identity: &Identity) -> String {
    format!(
        "{}V{}",
        identity.counter(),
        identity.key().to_ts_obfuscated()
    )
}

/// Parsea una export string TS3 (`counterV<clave ofuscada>`).
pub fn from_export_string(s: &str) -> Result<Identity, IdentityError> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(IdentityError::MalformedString {
            reason: "empty identity string",
        });
    }
    Identity::new_from_ts_str(trimmed).map_err(|_| IdentityError::MalformedString {
        reason: "expected TS3 export format `counterV<obfuscated key>`",
    })
}

/// Carga una identidad desde un archivo en formato export TS3.
pub fn load(path: &Path) -> Result<Identity, IdentityError> {
    let path = path.to_owned();
    let data = fs::read_to_string(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => IdentityError::NotFound { path: path.clone() },
        std::io::ErrorKind::InvalidData => IdentityError::NotUtf8 { path: path.clone() },
        _ => IdentityError::Io {
            path: path.clone(),
            source: e,
        },
    })?;
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Err(IdentityError::Malformed {
            path,
            reason: "file is empty",
        });
    }
    if !trimmed.contains('V') {
        return Err(IdentityError::Malformed {
            path,
            reason: "missing `counterV<obfuscated key>` format",
        });
    }
    Identity::new_from_ts_str(trimmed).map_err(|_| IdentityError::Malformed {
        path,
        reason: "not a valid TS3 identity export",
    })
}

/// Guarda la identidad en formato export TS3, creando directorios padre y
/// con permisos 0600 (también re-chmodea si el archivo ya existía con
/// permisos más laxos, mismo patrón que la spike fase 0).
pub fn save(path: &Path, identity: &Identity) -> Result<(), IdentityError> {
    write_private(path, export_string(identity).as_bytes())
}

/// Escritura privada compartida en espíritu con la spike: mkdir -p del padre,
/// open con mode 0600 y chmod 0600 posterior por si el archivo preexistía.
/// (Duplicada en `secrets.rs` a propósito: módulos autocontenidos.)
fn write_private(path: &Path, data: &[u8]) -> Result<(), IdentityError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| IdentityError::Io {
            path: path.to_owned(),
            source: e,
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .and_then(|mut f| f.write_all(data))
            .map_err(|e| IdentityError::Io {
                path: path.to_owned(),
                source: e,
            })?;
        let mut perms = fs::metadata(path)
            .map_err(|e| IdentityError::Io {
                path: path.to_owned(),
                source: e,
            })?
            .permissions();
        perms.set_mode(0o600);
        fs::set_permissions(path, perms).map_err(|e| IdentityError::Io {
            path: path.to_owned(),
            source: e,
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, data).map_err(|e| IdentityError::Io {
            path: path.to_owned(),
            source: e,
        })?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_util {
    //! Utilidades de test compartidas por `identity.rs` y `secrets.rs`:
    //! TempDir con limpieza por Drop y captura de logs de `tracing`
    //! (los tests de higiene 1.4 verifican que jamás se loguea material
    //! privado).

    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    /// Buffer compartido donde el suscriptor `fmt` de tracing vuelca los logs.
    #[derive(Clone, Default)]
    pub(crate) struct LogBuffer(Arc<Mutex<Vec<u8>>>);

    impl LogBuffer {
        pub(crate) fn new() -> Self {
            Self::default()
        }

        /// Contenido capturado hasta ahora, como String UTF-8 lossy.
        pub(crate) fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    // `pub(crate)` requerido en Writer/LogWriter: el trait MakeWriter es
    // público y su tipo asociado no puede exponer visibilidad menor.
    pub(crate) struct LogWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for LogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuffer {
        type Writer = LogWriter;

        fn make_writer(&self) -> Self::Writer {
            LogWriter(self.0.clone())
        }
    }

    /// Ejecuta `f` con un suscriptor fmt que captura TODOS los eventos
    /// (hasta TRACE, sin ANSI) en `buffer` y devuelve lo que produce `f`.
    /// Alcance thread-local: no toca el suscriptor global y convive con
    /// tests en paralelo.
    pub(crate) fn capture_logs<T>(buffer: &LogBuffer, f: impl FnOnce() -> T) -> T {
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(buffer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f)
    }

    /// Directorio temporal único bajo `std::env::temp_dir`, borrado al
    /// hacer Drop (también si el test entra en pánico).
    pub(crate) struct TempDir(PathBuf);

    impl TempDir {
        pub(crate) fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir =
                std::env::temp_dir().join(format!("bed-conn-{tag}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&dir).expect("creating temp dir");
            Self(dir)
        }

        pub(crate) fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::{LogBuffer, TempDir, capture_logs};
    use super::*;
    use std::time::{Duration, Instant};

    /// Marca distintiva para probar que los errores nunca contienen el
    /// contenido del archivo (la cadena malformada representa material
    /// privado y NO debe aparecer en Display ni en Debug del error).
    const GARBAGE_MARKER: &str = "GARBAGE-SECRET-a1b2c3";
    const GARBAGE: &str = "GARBAGE-SECRET-a1b2c3 this is not an identity";

    #[test]
    fn export_string_roundtrip_keeps_uid_and_counter() {
        let id = create();
        let s = export_string(&id);
        let parsed = from_export_string(&s).expect("own export must parse");
        assert_eq!(id.counter(), parsed.counter());
        assert_eq!(id.key().to_pub().get_uid(), parsed.key().to_pub().get_uid());
        assert_eq!(export_string(&parsed), s);
    }

    #[test]
    fn save_load_roundtrip_in_temp_dir() {
        let dir = TempDir::new("identity-roundtrip");
        let path = dir.path().join("nested").join("identity.txt");
        let id = create();
        save(&path, &id).expect("save");
        let loaded = load(&path).expect("load");
        assert_eq!(id.counter(), loaded.counter());
        assert_eq!(id.key().to_pub().get_uid(), loaded.key().to_pub().get_uid());
        assert_eq!(security_level(&id), security_level(&loaded));
    }

    #[test]
    #[cfg(unix)]
    fn saved_file_has_0600_mode_even_if_preexisting() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("identity-perms");
        let path = dir.path().join("identity.txt");
        let id = create();

        save(&path, &id).expect("save");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Reescribir sobre un archivo preexistente con permisos laxos
        // debe volver a dejarlo en 0600.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        save(&path, &id).expect("resave");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn malformed_export_strings_are_rejected() {
        for bad in ["", "   ", "no-marker-here", "abcV", "1Vnot!base64!"] {
            let err = from_export_string(bad).expect_err("must fail");
            assert!(
                matches!(err, IdentityError::MalformedString { .. }),
                "bad={bad:?}"
            );
        }
    }

    #[test]
    fn malformed_file_is_rejected_and_content_never_leaks_in_error() {
        let dir = TempDir::new("identity-malformed");
        let path = dir.path().join("identity.txt");
        fs::write(&path, GARBAGE).unwrap();

        let err = load(&path).expect_err("must fail");
        assert!(matches!(err, IdentityError::Malformed { .. }));
        assert!(!err.to_string().contains(GARBAGE_MARKER));
        assert!(!format!("{err:?}").contains(GARBAGE_MARKER));
    }

    #[test]
    fn missing_file_is_not_found_error() {
        let dir = TempDir::new("identity-missing");
        let path = dir.path().join("does-not-exist.txt");
        let err = load(&path).expect_err("must fail");
        assert!(matches!(err, IdentityError::NotFound { .. }));
    }

    #[test]
    fn error_display_never_contains_private_key_material() {
        let dir = TempDir::new("identity-bad-parent");
        // Padre que es un ARCHIVO: create_dir_all falla → error Io de
        // escritura, generado teniendo la identidad en juego.
        let blocker = dir.path().join("blocker");
        fs::write(&blocker, b"i am a file").unwrap();
        let path = blocker.join("identity.txt");

        let id = create();
        let export = export_string(&id);
        let head = export.get(..20).unwrap().to_owned();

        let io_err = save(&path, &id).expect_err("bad parent must fail");
        for rendered in [io_err.to_string(), format!("{io_err:?}")] {
            assert!(!rendered.contains(&head), "leaked: {rendered}");
        }
        let parse_err = from_export_string("").expect_err("empty");
        for rendered in [parse_err.to_string(), format!("{parse_err:?}")] {
            assert!(!rendered.contains(&head));
        }
    }

    #[test]
    fn upgrade_level_rejects_targets_over_the_bound() {
        let mut id = create();
        let before = security_level(&id);
        let err = upgrade_level(&mut id, MAX_UPGRADE_TARGET + 1).expect_err("must fail");
        assert!(matches!(err, IdentityError::LevelTargetTooHigh { .. }));
        // La identidad no se modificó.
        assert_eq!(security_level(&id), before);
    }

    #[test]
    fn upgrade_level_with_target_at_current_level_is_noop() {
        // PoW exponencial: en un nivel alto, +1 puede tardar demasiado para
        // un test. El camino no-op (target ≤ actual) se verifica aparte y
        // queda documentado como alternativa si el paso de abajo fuera lento.
        let mut id = create();
        let base = security_level(&id);
        assert_eq!(upgrade_level(&mut id, base).unwrap(), base);
        assert_eq!(upgrade_level(&mut id, base - 1).unwrap(), base);
    }

    #[test]
    fn upgrade_level_single_step_is_fast() {
        let mut id = create();
        let base = security_level(&id);
        let start = Instant::now();
        let achieved = upgrade_level(&mut id, base + 1).expect("tiny step must work");
        let elapsed = start.elapsed();
        println!("upgrade +1 level from {base}: {achieved} in {elapsed:?}");
        assert!(achieved > base);
        assert_eq!(security_level(&id), achieved);
        // Un paso (+1) debe ser cuestion de milisegundos; si este límite se
        // rompe, la PoW se disparó (revisar el tope/el nivel natural).
        assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    }

    /// Identidad REAL de fase 0 (`counterV<clave ofuscada>`, nivel 10).
    /// Solo se carga: jamás se imprime su contenido ni se reescribe.
    #[test]
    fn loads_real_phase0_identity_at_level_10() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.data/phase0/real_identity.txt");
        let id = load(&path).expect("real identity must load");
        assert_eq!(security_level(&id), 10, "real identity must be level 10");
    }

    #[test]
    fn log_hygiene_no_identity_material_in_captured_logs() {
        let buffer = LogBuffer::new();
        let (export, short_key_b64) = capture_logs(&buffer, || {
            let dir = TempDir::new("identity-logs");
            let path = dir.path().join("identity.txt");
            let id = create();
            let export = export_string(&id);
            // El Debug del fork imprime la clave privada cruda en base64
            // (`EccKeyPrivP256(<to_short>)`): es OTRA codificación del mismo
            // material y el test la vigila por separado.
            use base64::Engine as _;
            let short_key_b64 =
                base64::engine::general_purpose::STANDARD.encode(id.key().to_short());
            save(&path, &id).expect("save");
            let mut loaded = load(&path).expect("load");
            let level = security_level(&loaded);
            upgrade_level(&mut loaded, level).expect("noop upgrade");
            (export, short_key_b64)
        });

        // Nada del material privado puede aparecer en los logs: ni la
        // export string (o su prefijo), ni la clave cruda en base64.
        let logs = buffer.contents();
        assert!(!logs.contains(&export), "export string leaked to logs");
        let head = export.get(..20).unwrap();
        assert!(
            !logs.contains(head),
            "private prefix {head:?} leaked to logs"
        );
        assert!(
            !logs.contains(&short_key_b64),
            "raw private key (base64) leaked to logs"
        );
    }
}
