//! Resolución del directorio de datos y de las variables de entorno (tarea 1.6).
//!
//! * `BOT_EDICION_DATA_DIR` (default `./.data/bot-edicion`, relativo al CWD).
//! * `BOT_EDICION_MASTER_KEY`: passphrase age de las identidades (D18). La
//!   resolución vive aquí. Desde 0.3.0 hay DOS contratos:
//!   - [`master_key`] (LEGADO): solo lee la env; los call sites aún no
//!     migrados la usan.
//!   - [`master_key_resolved`] (nuevo): la env manda; si falta, se lee
//!     `<dir>/master.key`; si tampoco existe, se GENERA ahí mismo y se
//!     guarda con permisos 0600. Así conectar a un servidor no exige
//!     `.env` (base de la tool `server_connect` de 0.3.0).
//!     AVISO: si ya hay identidades cifradas con la clave de un `master.key`
//!     previo, BORRAR ese archivo (sin tener la env) = perder esas
//!     identidades admin (age no descifra sin la passphrase correcta).
//!     La generación es con CREACIÓN EXCLUSIVA bajo un cerrojo de proceso
//!     (MAJOR 1 del review 0.3.0): dos resoluciones concurrentes nunca
//!     generan dos claves distintas; quien pierde la carrera LEE y devuelve
//!     la clave del ganador (jamás sobrescribe).
//!
//! Además, TODO read-modify-write de `profiles.toml` va por
//! [`update_profiles`]: carga + edición + validación + guardado bajo un
//! cerrojo de persistencia de proceso (MAJOR 2 del review 0.3.0), para que
//! dos escritores concurrentes (enrol + CLI, dos `server_connect`) no se
//! pisen y un lector no vea un TOML a medio escribir
//! ([`read_profiles_consistent`]).
//! * `BOT_EDICION_PRIVILEGE_KEY`: la privilege key la lee SOLO `enroll` (D7),
//!   de env o stdin; no existe argumento CLI para ella y su valor jamás se
//!   imprime ni se guarda.
//!
//! Distribución de archivos:
//!
//! ```text
//! <data>/master.key                        (0600; passphrase age auto-generada si no hay env)
//! <data>/profiles.toml
//! <data>/profiles/<nombre>/identity.age    (0600, cifrado age)
//! <data>/profiles/<nombre>/snapshots/      (tarea 5.5: *.json, atómicos)
//! <data>/profiles/<nombre>/audit.jsonl     (tarea 3.6)
//! <data>/profiles/<nombre>/probes_state.json (tarea 4.1)
//! <data>/templates/*.toml                  (tarea 5.5: plantillas custom)
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::profiles::Profiles;
use bed_conn::secrets::SecretError;

pub const DATA_DIR_ENV: &str = "BOT_EDICION_DATA_DIR";
pub const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
pub const PRIVILEGE_KEY_ENV: &str = "BOT_EDICION_PRIVILEGE_KEY";
pub const DEFAULT_DATA_DIR: &str = "./.data/bot-edicion";
/// Prefijo de nickname por defecto (D9): "<prefijo> (EDITOR)".
pub const DEFAULT_NICKNAME_PREFIX: &str = "Bot Edicion";

/// Directorio de datos: variable de entorno o default relativo al CWD.
#[must_use]
pub fn data_dir() -> PathBuf {
    std::env::var_os(DATA_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR))
}

/// Directorio de datos con override de CLI (`serve --data-dir`): el flag
/// manda sobre la variable de entorno.
#[must_use]
pub fn data_dir_with(cli_override: Option<PathBuf>) -> PathBuf {
    cli_override.unwrap_or_else(data_dir)
}

/// Ruta de `profiles.toml` dentro del directorio de datos.
#[must_use]
pub fn profiles_toml(dir: &Path) -> PathBuf {
    dir.join("profiles.toml")
}

/// Ruta de la identidad cifrada de un perfil (D18).
#[must_use]
pub fn identity_file(dir: &Path, profile: &str) -> PathBuf {
    dir.join("profiles").join(profile).join("identity.age")
}

/// Ruta de la auditoría de un perfil (tarea 3.6): `<data>/profiles/<p>/audit.jsonl`.
#[must_use]
pub fn audit_file(dir: &Path, profile: &str) -> PathBuf {
    dir.join("profiles").join(profile).join("audit.jsonl")
}

/// Ruta del libro contable de probes (tarea 4.1):
/// `<data>/profiles/<p>/probes_state.json`.
#[must_use]
pub fn probes_state_file(dir: &Path, profile: &str) -> PathBuf {
    dir.join("profiles").join(profile).join("probes_state.json")
}

/// Directorio de snapshots de un perfil (tarea 5.5, tools de seguridad):
/// `<data>/profiles/<p>/snapshots/`. Los ficheros son `<unix-millis>.json`
/// (los automáticos del executor, `auto-<unix-millis>.json`).
#[must_use]
pub fn snapshots_dir(dir: &Path, profile: &str) -> PathBuf {
    dir.join("profiles").join(profile).join("snapshots")
}

/// Directorio de plantillas CUSTOM del dueño (tarea 5.5):
/// `<data>/templates/*.toml` (las tres incluidas van embebidas en el binario;
/// éstas son las que añade el comprador).
#[must_use]
pub fn templates_dir(dir: &Path) -> PathBuf {
    dir.join("templates")
}

/// Ruta de la clave maestra auto-generada: `<dir>/master.key`.
#[must_use]
pub fn master_key_file(dir: &Path) -> PathBuf {
    dir.join("master.key")
}

/// Error al descifrar la identidad de un perfil, con la guía de migración de
/// 0.3.0: sin `.env` la clave maestra se resuelve por archivo (o se
/// auto-genera en `<dir>/master.key`), así que una identidad cifrada con OTRA
/// passphrase sólo se recupera fijando la env original o restaurando el
/// `master.key` original. El mensaje SIEMPRE menciona la env para guiar al
/// dueño (lo usa `identity export`, `profile test` y `connect_profile`).
pub fn identity_decrypt_error(cause: SecretError) -> CliError {
    CliError::Message(format!(
        "descifrar la identidad falló ({cause}): si fue cifrada con otra \
         clave maestra, define la variable {MASTER_KEY_ENV} con la passphrase \
         original (o restaura el master.key original) \
         / decryption failed: if it was encrypted with a different master \
         key, set {MASTER_KEY_ENV} to the original passphrase (or restore \
         the original master.key file)"
    ))
}

/// Carga la identidad YA enrolada de un perfil (el camino ÚNICO compartido
/// por `connect_profile` en `server.rs` y el re-enrol de `server_connect`
/// en `tools/conn.rs`, 0.3.1): `identity.age` cifrada con age + master key
/// resuelta env → archivo → auto-generada. Errores como [`CliError`]
/// (`tools/conn.rs` lo mapea a ToolError).
pub(crate) fn load_profile_identity(
    dir: &Path,
    profile: &str,
) -> Result<bed_conn::identity::Identity, CliError> {
    let identity_path = identity_file(dir, profile);
    if !identity_path.exists() {
        return Err(CliError::Message(format!(
            "the profile '{profile}' has no enrolled identity: missing {} (run \
             `bot-edicion enroll`) / Spanish: el perfil '{profile}' no tiene \
             identidad enrolada: falta {} (ejecuta `bot-edicion enroll`)",
            identity_path.display(),
            identity_path.display()
        )));
    }
    let master_key = master_key_resolved(dir)?;
    let plaintext = bed_conn::secrets::AgeFileStore
        .load(&identity_path, &master_key)
        .map_err(identity_decrypt_error)?;
    let export = std::str::from_utf8(&plaintext).map_err(|_| {
        CliError::Message(format!(
            "la identidad descifrada de '{profile}' no es UTF-8 válido"
        ))
    })?;
    Ok(bed_conn::identity::from_export_string(export)?)
}

/// Passphrase age de las identidades (D18) resuelta SIN exigir `.env`, en
/// ESTE orden:
///
/// 1. la env `BOT_EDICION_MASTER_KEY` no vacía → esa (la env SIEMPRE manda:
///    quien tenga `.env` sigue igual);
/// 2. si `<dir>/master.key` existe → se lee y se recorta (trim); vacía →
///    error claro (archivo truncado o basura);
/// 3. si no existe → se GENERA una passphrase aleatoria de 64 hex chars
///    (32 bytes), se escribe en el archivo con permisos 0600 (unix) y se
///    devuelve. La segunda llamada devuelve LO MISMO: no regenera.
///
/// AVISO (pérdida de datos): si ya hay identidades cifradas con la clave de
/// un `master.key` previo, borrar el archivo (sin tener la env) genera otra
/// DISTINTA y esas identidades admin quedan irrecuperables.
///
/// Ningún error incluye el valor de la clave (es un secreto).
///
/// MAJOR 1 (review 0.3.0): la generación usa CREACIÓN EXCLUSIVA
/// (`create_new`) y TODO el camino de disco va bajo un cerrojo de PROCESO:
/// sin él, dos enrols concurrentes podían generar DOS claves distintas y
/// dejar una identidad cifrada con una clave perdida. Con él, el perdedor
/// de la carrera relee el archivo y devuelve la clave del ganador; el
/// cerrojo además impide que un lector concurrente vea el archivo a medio
/// escribir (se crea y se llena bajo el mismo lock).
pub fn master_key_resolved(dir: &Path) -> Result<String, CliError> {
    // 1) La env SIEMPRE manda (misma semántica que `master_key`; no toca
    //    disco: no necesita el cerrojo).
    if let Ok(key) = std::env::var(MASTER_KEY_ENV)
        && !key.is_empty()
    {
        return Ok(key);
    }
    // Cerrojo de PROCESO: serializa leer/generar `master.key` (MAJOR 1).
    let _guard = MASTER_KEY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let path = master_key_file(dir);
    // 2) Archivo presente: se lee y se recorta; vacío → error claro.
    if path.exists() {
        return leer_master_key(&path);
    }
    // 3) Sin env y sin archivo: generar y CREAR EN EXCLUSIVO (0600) para que
    // la siguiente llamada devuelva LO MISMO. Si otro ganó la carrera entre
    // el `exists` y el `create_new` (`AlreadyExists`), se devuelve SU clave
    // leyendo el archivo: NUNCA se sobrescribe (una identidad cifrada con
    // esa clave quedaría irrecuperable).
    let key = random_passphrase_hex();
    match write_private_exclusive(&path, key.as_bytes()) {
        Ok(()) => Ok(key),
        Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => leer_master_key(&path),
        Err(cause) => Err(CliError::Message(format!(
            "guardando la clave maestra {}: {cause}",
            path.display()
        ))),
    }
}

/// Cerrojo de PROCESO de [`master_key_resolved`] (MAJOR 1 del review
/// 0.3.0): la generación exclusiva + la lectura del archivo nunca se
/// solapan, así que nadie ve un `master.key` a medio escribir y nunca
/// conviven dos generaciones.
static MASTER_KEY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Lee `master.key` existente y devuelve su contenido recortado; vacío →
/// error claro (el archivo EXISTE: regenerar perdería las identidades
/// cifradas con él). Bajo el cerrojo de [`master_key_resolved`] nadie ve
/// una escritura a medias.
fn leer_master_key(path: &Path) -> Result<String, CliError> {
    let contenido = std::fs::read_to_string(path).map_err(|error| {
        CliError::Message(format!(
            "leyendo la clave maestra {}: {error}",
            path.display()
        ))
    })?;
    let key = contenido.trim();
    if key.is_empty() {
        return Err(CliError::Message(format!(
            "la clave maestra {} existe pero está vacía (¿basura o truncada?): \
             es la passphrase age que cifra las identidades; define \
             {MASTER_KEY_ENV} o borra el archivo para regenerarla \
             (SOLO si ninguna identidad está cifrada aún con la clave anterior)",
            path.display()
        )));
    }
    Ok(key.to_owned())
}

/// Passphrase aleatoria: 32 bytes de entropía → 64 hex chars.
fn random_passphrase_hex() -> String {
    let bytes: [u8; 32] = rand::random();
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Escritura privada con CREACIÓN EXCLUSIVA (para `master.key`, MAJOR 1 del
/// review 0.3.0): mkdir -p del padre, open con `create_new(true)` y mode
/// 0600 — si el archivo YA existe falla con `AlreadyExists` y NO se toca
/// (el ganador de la carrera conserva su clave; el perdedor la lee en
/// [`master_key_resolved`], jamás sobrescribe).
fn write_private_exclusive(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(data)?;
        let mut perms = std::fs::metadata(path)?.permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(path, perms)?;
    }
    #[cfg(not(unix))]
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        std::io::Write::write_all(&mut file, data)?;
    }
    Ok(())
}

/// Carga `profiles.toml`; si el archivo no existe devuelve el conjunto vacío.
pub fn load_profiles(dir: &Path) -> Result<Profiles, CliError> {
    let path = profiles_toml(dir);
    if !path.exists() {
        return Ok(Profiles {
            profiles: BTreeMap::new(),
        });
    }
    Ok(Profiles::load(&path)?)
}

/// Cerrojo de persistencia de perfiles a nivel de PROCESO (MAJOR 2 del
/// review 0.3.0): TODO read-modify-write de `profiles.toml` (el enrol, el
/// upsert del manager y la CLI de perfiles/protect) pasa por
/// [`update_profiles`], que hace load + edición + validación + save bajo
/// este cerrojo. Así dos escritores concurrentes no se pisan (el segundo
/// relee lo que el primero guardó) y [`read_profiles_consistent`] nunca ve
/// un TOML a medio escribir (`save` escribe el archivo completo).
static PROFILES_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Edición ATÓMICA de `profiles.toml` (MAJOR 2 del review 0.3.0): bajo el
/// cerrojo de persistencia de proceso, CARGA el estado FRESCO del disco,
/// aplica `edit`, valida el resultado y guarda. Si `edit` falla, NADA se
/// escribe. Devuelve lo que devuelva `edit`. La usan `enroll_core`, el
/// upsert del manager y la CLI (`profile remove`, `profile set-nickname`,
/// `protect add|remove`).
pub fn update_profiles<T>(
    dir: &Path,
    edit: impl FnOnce(&mut Profiles) -> Result<T, CliError>,
) -> Result<T, CliError> {
    let _guard = PROFILES_WRITE.lock().unwrap_or_else(|p| p.into_inner());
    let mut profiles = load_profiles(dir)?;
    let value = edit(&mut profiles)?;
    profiles.validate()?;
    save_profiles(dir, &profiles)?;
    Ok(value)
}

/// Lectura CONSISTENTE de `profiles.toml` (MAJOR 2 del review 0.3.0): la
/// misma lectura que [`load_profiles`] pero bajo el cerrojo de persistencia,
/// para los caminos que recargan el estado mientras puede haber un escritor
/// concurrente (`enroll_core`, la recarga del manager tras un enrol) — sin
/// él, un lector podría ver el TOML truncado de un `save` a medias.
pub fn read_profiles_consistent(dir: &Path) -> Result<Profiles, CliError> {
    let _guard = PROFILES_WRITE.lock().unwrap_or_else(|p| p.into_inner());
    load_profiles(dir)
}

/// Guarda `profiles.toml` (crea el directorio de datos si falta).
pub fn save_profiles(dir: &Path, profiles: &Profiles) -> Result<(), CliError> {
    Ok(Profiles::save(&profiles_toml(dir), profiles)?)
}

/// Nombre de perfil seguro como componente de ruta
/// (`<data>/profiles/<nombre>/identity.age`): sin separadores ni travesías.
pub fn validate_profile_name(name: &str) -> Result<String, CliError> {
    let valido = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valido {
        Ok(name.to_owned())
    } else {
        Err(CliError::Message(format!(
            "nombre de perfil inválido: {name:?} (usa de 1 a 64 caracteres de [A-Za-z0-9_-])"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Directorio temporal único bajo std::env::temp_dir; se borra al soltarlo.
    struct TempDir(PathBuf);

    impl TempDir {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj del sistema avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-data-{}-{}-{tag}",
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).expect("crear directorio temporal");
            Self(dir)
        }

        fn ruta(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Cerrojo para tocar la env del proceso desde los tests: mutar el
    /// entorno no es thread-safe y los tests de Rust corren en paralelo, así
    /// que todo test que use estas ayudas toma el lock primero.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Quita `MASTER_KEY_ENV` y devuelve el valor previo (para restaurarlo).
    /// SAFETY: el llamador mantiene `ENV_LOCK`; ningún otro hilo del proceso
    /// toca esta variable a la vez.
    fn quitar_env() -> Option<String> {
        let previo = std::env::var(MASTER_KEY_ENV).ok();
        unsafe { std::env::remove_var(MASTER_KEY_ENV) };
        previo
    }

    /// Fija `MASTER_KEY_ENV`. SAFETY: ídem.
    fn poner_env(valor: &str) {
        unsafe { std::env::set_var(MASTER_KEY_ENV, valor) };
    }

    /// Restaura el valor previo. SAFETY: ídem.
    fn restaurar_env(previo: Option<String>) {
        match previo {
            Some(valor) => poner_env(&valor),
            None => unsafe { std::env::remove_var(MASTER_KEY_ENV) },
        }
    }

    /// La env SIEMPRE manda: aunque exista `master.key` con otra clave, la
    /// resolución devuelve la env y el archivo queda intacto.
    #[test]
    fn env_gana_sobre_el_archivo() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-env-gana");
        let path = master_key_file(tmp.ruta());
        std::fs::write(&path, "clave-del-archivo").expect("escribir master.key");

        let previo = quitar_env();
        poner_env("clave-de-la-env");
        let key = master_key_resolved(tmp.ruta()).expect("la env manda");
        restaurar_env(previo);

        assert_eq!(key, "clave-de-la-env");
        assert_eq!(
            std::fs::read_to_string(&path).expect("releer master.key"),
            "clave-del-archivo",
            "el archivo no debe tocarse cuando la env manda"
        );
    }

    /// Sin env, el archivo se lee, se recorta (trim) y se usa tal cual.
    #[test]
    fn archivo_se_lee_y_se_recorta() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-archivo");
        let path = master_key_file(tmp.ruta());
        std::fs::write(&path, "  clave-del-archivo \n").expect("escribir master.key");

        let previo = quitar_env();
        let key = master_key_resolved(tmp.ruta()).expect("leer del archivo");
        restaurar_env(previo);

        assert_eq!(key, "clave-del-archivo");
    }

    /// Sin env y sin archivo se GENERA una passphrase de 64 hex chars; se
    /// persiste en `<dir>/master.key` y una segunda llamada devuelve LO
    /// MISMO (no regenera).
    #[test]
    fn se_genera_si_falta_y_es_estable() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-genera");
        let path = master_key_file(tmp.ruta());
        assert!(!path.exists(), "el fixture parte sin master.key");

        let previo = quitar_env();
        let primera = master_key_resolved(tmp.ruta()).expect("generar");
        let segunda = master_key_resolved(tmp.ruta()).expect("segunda llamada");
        restaurar_env(previo);

        assert_eq!(primera.len(), 64, "32 bytes → 64 hex chars");
        assert!(
            primera.chars().all(|c| c.is_ascii_hexdigit()),
            "la passphrase generada debe ser hex"
        );
        assert_eq!(
            primera, segunda,
            "no debe regenerarse en la segunda llamada"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("releer master.key"),
            primera,
            "el archivo debe contener la passphrase generada"
        );
    }

    /// La clave auto-generada queda en el disco con permisos 0600 (unix).
    #[test]
    #[cfg(unix)]
    fn archivo_generado_queda_0600() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-perms");

        let previo = quitar_env();
        master_key_resolved(tmp.ruta()).expect("generar");
        restaurar_env(previo);

        let mode = std::fs::metadata(master_key_file(tmp.ruta()))
            .expect("metadata de master.key")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "master.key debe quedar 0600");
    }

    /// El directorio padre se crea si falta (data dir aún no creado).
    #[test]
    fn creacion_crea_el_directorio_padre() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-mkdir");
        let anidado = tmp.ruta().join("datos").join("nuevo");

        let previo = quitar_env();
        let key = master_key_resolved(&anidado).expect("generar en dir nuevo");
        restaurar_env(previo);

        assert_eq!(key.len(), 64);
        assert!(
            master_key_file(&anidado).exists(),
            "el directorio padre debe haberse creado"
        );
    }

    /// MAJOR 2 (review 0.3.0): `update_profiles` hace load + edición +
    /// validación + save de forma atómica y devuelve el valor de la edición;
    /// si la edición falla, el archivo NO se toca.
    #[test]
    fn update_profiles_edita_y_un_error_no_escribe() {
        use crate::profiles::{ClientMode, Profile};

        let tmp = TempDir::nuevo("update-profiles");
        let dir = tmp.ruta();
        let perfil = |host: &str| Profile {
            host: host.to_owned(),
            port: 9987,
            client_mode: ClientMode::Auto,
            nickname_prefix: "Bot Edicion".to_owned(),
            rate_limit_cmds_per_sec: 4,
            probe_concurrency: 3,
            protected_server_groups: Vec::new(),
        };

        // Edición OK: inserta y persiste.
        let devuelto = update_profiles(dir, |all| {
            all.profiles.insert("nuevo".to_owned(), perfil("teaspeak"));
            Ok("hecho")
        })
        .expect("update ok");
        assert_eq!(devuelto, "hecho");
        assert_eq!(
            load_profiles(dir)
                .expect("recargar")
                .get("nuevo")
                .expect("perfil")
                .host,
            "teaspeak",
            "la edición quedó persistida"
        );

        // Edición con error: NADA se escribe (el archivo queda como estaba).
        let error = update_profiles(dir, |all| {
            all.profiles.insert("otro".to_owned(), perfil("x"));
            Err::<(), _>(CliError::Message("fallo de edición".to_owned()))
        })
        .expect_err("la edición falla");
        assert!(error.to_string().contains("fallo de edición"));
        let all = load_profiles(dir).expect("recargar tras el fallo");
        assert!(all.get("otro").is_none(), "el fallo no persiste nada");
        assert!(all.get("nuevo").is_some(), "lo previo sigue intacto");
    }

    /// MAJOR 1 (review 0.3.0): N hilos concurrentes resuelven la clave SIN
    /// env sobre el MISMO directorio — todos reciben LA MISMA passphrase y
    /// el archivo contiene exactamente esa (creación exclusiva + cerrojo de
    /// proceso: jamás dos claves, jamás una identidad cifrada con una clave
    /// perdida).
    #[test]
    fn resolucion_concurrente_genera_una_sola_clave() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-concurrente");
        let previo = quitar_env();

        let dir = tmp.ruta().to_path_buf();
        let claves: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let dir = dir.clone();
                    scope.spawn(move || {
                        master_key_resolved(&dir)
                            .unwrap_or_else(|e| panic!("hilo {i}: resolver sin env: {e}"))
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("hilo de resolución"))
                .collect()
        });
        restaurar_env(previo);

        let primera = claves
            .first()
            .expect("al menos un hilo devolvió clave")
            .clone();
        assert_eq!(primera.len(), 64, "32 bytes → 64 hex chars");
        for (i, clave) in claves.iter().enumerate() {
            assert_eq!(clave, &primera, "el hilo {i} vio la MISMA clave");
        }
        assert_eq!(
            std::fs::read_to_string(master_key_file(tmp.ruta())).expect("releer master.key"),
            primera,
            "el archivo contiene la clave compartida (una sola generación)"
        );
    }

    /// Archivo vacío (o solo blancos) → error claro que menciona la ruta y
    /// la env; y la env VACÍA no manda: cae al archivo.
    #[test]
    fn archivo_vacio_da_error_y_env_vacia_cae_al_archivo() {
        let _guard = ENV_LOCK.lock().expect("cerrojo env");
        let tmp = TempDir::nuevo("master-vacio");
        let path = master_key_file(tmp.ruta());
        std::fs::write(&path, "   \n\t").expect("escribir master.key en blanco");

        let previo = quitar_env();
        let error = master_key_resolved(tmp.ruta()).expect_err("archivo vacío");
        let mensaje = error.to_string();
        restaurar_env(previo);

        assert!(mensaje.contains("vacía"), "mensaje claro: {mensaje}");
        assert!(
            mensaje.contains(MASTER_KEY_ENV),
            "el error debe mencionar la env: {mensaje}"
        );
        assert!(
            mensaje.contains("master.key"),
            "el error debe mencionar el archivo: {mensaje}"
        );

        // La env presente pero VACÍA no cuenta como "no vacía": cae al
        // archivo y usa su contenido.
        let previo = quitar_env();
        poner_env("");
        std::fs::write(&path, "clave-real").expect("reescribir master.key");
        let key = master_key_resolved(tmp.ruta()).expect("env vacía cae al archivo");
        restaurar_env(previo);
        assert_eq!(key, "clave-real");
    }
}
