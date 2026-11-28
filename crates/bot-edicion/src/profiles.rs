//! Perfiles multi-servidor del Bot Edicion: `/data/profiles.toml` (tarea 1.5).
//!
//! Cada servidor administrado es un bloque `[profiles.<nombre>]`. Ejemplo
//! completo de `profiles.toml`:
//!
//! ```toml
//! # Perfil de desarrollo: TeaSpeak local de Docker (plan D15).
//! [profiles.local]
//! host = "teaspeak"
//! port = 9987
//! client_mode = "teaspeak"        # auto | teaspeak | ts3 (decisión D4)
//! nickname_prefix = "Bot Edicion" # D9: "Bot Edicion (EDITOR)" / "Bot Edicion (TESTER-n)"
//! rate_limit_cmds_per_sec = 4     # D8: comandos por segundo (1..=20)
//! probe_concurrency = 3           # probes simultáneos (1..=8)
//! protected_server_groups = [6]   # G2: solo modificables por CLI, jamás por la IA
//!
//! # Perfil del servidor real (solo validación final, D15).
//! [profiles.principal]
//! host = "cambia-este-host.example.com"
//! port = 9987
//! client_mode = "auto"
//! nickname_prefix = "Bot Edicion"
//! rate_limit_cmds_per_sec = 4
//! probe_concurrency = 3
//! protected_server_groups = []
//! ```
//!
//! Los campos con `#[serde(default)]` se pueden omitir y toman los valores
//! por defecto documentados en cada campo.
//!
//! Nota: esta versión de `ProfileError` NO usa `thiserror` porque todavía no
//! está declarada en `crates/bot-edicion/Cargo.toml` (ese archivo está vetado
//! para tareas paralelas); los impls manuales son equivalentes a los que
//! genera la macro y el cambio a derive es directo si el orquestador la añade.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Máximo de caracteres del prefijo de nickname (D9): el servidor limita el
/// nickname completo a ~30 y el sufijo " (EDITOR)" añade 9.
const MAX_NICKNAME_PREFIX_CHARS: usize = 20;

fn default_nickname_prefix() -> String {
    "Bot Edicion".to_string()
}

fn default_rate() -> u32 {
    4
}

fn default_probes() -> u32 {
    3
}

/// Errores de carga, guardado y validación de perfiles.
#[derive(Debug)]
pub enum ProfileError {
    /// Fallo de E/S leyendo o escribiendo el archivo.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// El archivo no es TOML válido (sintaxis o tipos). El mensaje incluye la
    /// posición (línea/columna) que reporta el crate `toml` cuando la conoce.
    Parse { path: PathBuf, message: String },
    /// No se pudo generar el TOML de salida (no debería ocurrir con este modelo).
    Serialize { message: String },
    /// Un perfil concreto no pasa la validación de rangos/límites.
    Invalid { profile: String, message: String },
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileError::Io { path, source } => {
                write!(f, "error de E/S en {}: {source}", path.display())
            }
            ProfileError::Parse { path, message } => {
                write!(f, "{}: {message}", path.display())
            }
            ProfileError::Serialize { message } => {
                write!(f, "no se pudo serializar el TOML: {message}")
            }
            ProfileError::Invalid { profile, message } => {
                write!(f, "perfil '{profile}' inválido: {message}")
            }
        }
    }
}

impl std::error::Error for ProfileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ProfileError::Io { source, .. } => Some(source),
            ProfileError::Parse { .. } | ProfileError::Serialize { .. } => None,
            ProfileError::Invalid { .. } => None,
        }
    }
}

/// Modo de cliente con el que el EDITOR se presenta al servidor (decisión D4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientMode {
    /// Intenta teaspeak y cae a ts3 si falla.
    #[default]
    Auto,
    Teaspeak,
    Ts3,
}

/// Un servidor TeaSpeak administrado por el Bot Edicion.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub client_mode: ClientMode,
    /// Prefijo de nickname: "Bot Edicion (EDITOR)" / "Bot Edicion (TESTER-n)".
    #[serde(default = "default_nickname_prefix")]
    pub nickname_prefix: String,
    #[serde(default = "default_rate", rename = "rate_limit_cmds_per_sec")]
    pub rate_limit_cmds_per_sec: u32,
    #[serde(default = "default_probes")]
    pub probe_concurrency: u32,
    /// Grupos protegidos G2 (solo modificables por CLI, jamás por la IA).
    #[serde(default)]
    pub protected_server_groups: Vec<u32>,
}

impl Profile {
    /// Comprueba los rangos del modelo (host, puerto, límites D8 y probes, D9).
    fn validate(&self, name: &str) -> Result<(), ProfileError> {
        let invalid = |message: String| ProfileError::Invalid {
            profile: name.to_string(),
            message,
        };
        if self.host.is_empty() {
            return Err(invalid("host no puede estar vacío".to_string()));
        }
        if !(1..=65535).contains(&self.port) {
            // Con u16 solo puede fallar el 0; el rango completo queda explícito.
            return Err(invalid(format!(
                "puerto fuera de rango (1..=65535): {}",
                self.port
            )));
        }
        if !(1..=20).contains(&self.rate_limit_cmds_per_sec) {
            return Err(invalid(format!(
                "rate_limit_cmds_per_sec fuera de rango (1..=20): {}",
                self.rate_limit_cmds_per_sec
            )));
        }
        if !(1..=8).contains(&self.probe_concurrency) {
            return Err(invalid(format!(
                "probe_concurrency fuera de rango (1..=8): {}",
                self.probe_concurrency
            )));
        }
        let len = self.nickname_prefix.chars().count();
        if len > MAX_NICKNAME_PREFIX_CHARS {
            return Err(invalid(format!(
                "nickname_prefix demasiado largo ({len} caracteres; máximo {MAX_NICKNAME_PREFIX_CHARS})"
            )));
        }
        Ok(())
    }
}

/// Conjunto de perfiles tal como vive en `/data/profiles.toml`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Profiles {
    pub profiles: BTreeMap<String, Profile>,
}

impl Profiles {
    /// Carga y parsea `profiles.toml`. Los errores de parseo incluyen la
    /// posición (línea/columna) que aporta el crate `toml`.
    pub fn load(path: &Path) -> Result<Profiles, ProfileError> {
        let text = std::fs::read_to_string(path).map_err(|source| ProfileError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&text).map_err(|err| ProfileError::Parse {
            path: path.to_path_buf(),
            message: parse_position(&text, &err),
        })
    }

    /// Escribe el TOML con formato legible (pretty) y crea los directorios
    /// padre si faltan.
    pub fn save(path: &Path, profiles: &Profiles) -> Result<(), ProfileError> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|source| ProfileError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let text = toml::to_string_pretty(profiles).map_err(|err| ProfileError::Serialize {
            message: err.to_string(),
        })?;
        std::fs::write(path, text).map_err(|source| ProfileError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    /// Busca un perfil por su nombre en `profiles.toml`.
    pub fn get(&self, name: &str) -> Option<&Profile> {
        self.profiles.get(name)
    }

    /// Valida todos los perfiles; devuelve el primer fallo (orden de nombre).
    pub fn validate(&self) -> Result<(), ProfileError> {
        for (name, profile) in &self.profiles {
            profile.validate(name)?;
        }
        Ok(())
    }
}

/// Traduce el span en bytes que da el crate `toml` a "línea L, columna C"
/// (1-based). Sin span disponible, devuelve el mensaje tal cual.
fn parse_position(text: &str, err: &toml::de::Error) -> String {
    let Some(span) = err.span() else {
        return err.to_string();
    };
    let Some(before) = text.get(..span.start.min(text.len())) else {
        // El span no cae en un límite de carácter (no debería ocurrir).
        return err.to_string();
    };
    let line = before.matches('\n').count() + 1;
    let column = match before.rfind('\n') {
        Some(last_nl) => before[last_nl + 1..].chars().count() + 1,
        None => before.chars().count() + 1,
    };
    format!("línea {line}, columna {column}: {}", err.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ejemplo completo válido (el mismo del doc comment del módulo).
    fn toml_valido() -> String {
        String::from(
            r#"
[profiles.local]
host = "teaspeak"
port = 9987
client_mode = "teaspeak"
nickname_prefix = "Bot Edicion"
rate_limit_cmds_per_sec = 4
probe_concurrency = 3
protected_server_groups = [6]

[profiles.principal]
host = "servidor.example.com"
port = 9987
"#,
        )
    }

    /// Perfil base válido para las pruebas de validate().
    fn perfil_valido() -> Profile {
        Profile {
            host: "teaspeak".to_string(),
            port: 9987,
            client_mode: ClientMode::Auto,
            nickname_prefix: "Bot Edicion".to_string(),
            rate_limit_cmds_per_sec: 4,
            probe_concurrency: 3,
            protected_server_groups: Vec::new(),
        }
    }

    fn perfiles_con_uno(nombre: &str, perfil: Profile) -> Profiles {
        Profiles {
            profiles: BTreeMap::from([(nombre.to_string(), perfil)]),
        }
    }

    /// Directorio temporal único bajo std::env::temp_dir; se borra al soltarlo.
    struct TempDir(PathBuf);

    impl TempDir {
        fn nuevo(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("el reloj del sistema avanza")
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "bot-edicion-profiles-{}-{}-{tag}",
                std::process::id(),
                nanos
            ));
            std::fs::create_dir_all(&dir).expect("crear directorio temporal");
            Self(dir)
        }

        fn ruta(&self, nombre: &str) -> PathBuf {
            self.0.join(nombre)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn toml_valido_parsea_todos_los_campos() {
        let perfiles: Profiles = toml::from_str(&toml_valido()).expect("TOML válido");
        assert_eq!(perfiles.profiles.len(), 2);
        let local = perfiles.get("local").expect("perfil local");
        assert_eq!(local.host, "teaspeak");
        assert_eq!(local.port, 9987);
        assert_eq!(local.client_mode, ClientMode::Teaspeak);
        assert_eq!(local.nickname_prefix, "Bot Edicion");
        assert_eq!(local.rate_limit_cmds_per_sec, 4);
        assert_eq!(local.probe_concurrency, 3);
        assert_eq!(local.protected_server_groups, vec![6]);
        let principal = perfiles.get("principal").expect("perfil principal");
        assert_eq!(principal.host, "servidor.example.com");
        assert_eq!(principal.client_mode, ClientMode::Auto);
    }

    #[test]
    fn campo_desconocido_rechazado() {
        let toml = "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\nextra = 1\n";
        let err = toml::from_str::<Profiles>(toml).expect_err("deny_unknown_fields");
        assert!(err.to_string().contains("unknown field"), "mensaje: {err}");
    }

    #[test]
    fn sintaxis_invalida_incluye_linea_y_columna() {
        let tmp = TempDir::nuevo("sintaxis");
        let ruta = tmp.ruta("profiles.toml");
        std::fs::write(
            &ruta,
            "[profiles.local]\nhost = \"teaspeak\"\nport = = 9987",
        )
        .expect("escribir fixture");
        let err = Profiles::load(&ruta).expect_err("TOML con sintaxis inválida");
        let mensaje = err.to_string();
        assert!(
            mensaje.contains("línea 3"),
            "mensaje sin posición: {mensaje}"
        );
        assert!(
            mensaje.contains("columna"),
            "mensaje sin columna: {mensaje}"
        );
    }

    #[test]
    fn client_mode_desconocido_rechazado() {
        let toml = "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\nclient_mode = \"steam\"\n";
        let err = toml::from_str::<Profiles>(toml).expect_err("variante desconocida");
        assert!(err.to_string().contains("steam"), "mensaje: {err}");
    }

    #[test]
    fn tabla_duplicada_rechazada() {
        let toml = "[profiles.local]\nhost = \"a\"\nport = 1\n\n[profiles.local]\nhost = \"b\"\nport = 2\n";
        assert!(
            toml::from_str::<Profiles>(toml).is_err(),
            "TOML rechaza tablas duplicadas"
        );
    }

    #[test]
    fn puerto_65536_rechazado_al_parsear() {
        // u16 no representa 65536: el error salta en la deserialización TOML
        // (validate() solo puede ver el 0, el otro extremo del rango).
        let toml = "[profiles.local]\nhost = \"teaspeak\"\nport = 65536\n";
        assert!(toml::from_str::<Profiles>(toml).is_err());
    }

    #[test]
    fn defaults_se_aplican_cuando_se_omiten() {
        assert_eq!(default_nickname_prefix(), "Bot Edicion");
        assert_eq!(default_rate(), 4);
        assert_eq!(default_probes(), 3);
        let toml = "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n";
        let p = toml::from_str::<Profiles>(toml)
            .expect("mínimo válido")
            .get("local")
            .expect("perfil local")
            .clone();
        assert_eq!(p.client_mode, ClientMode::Auto);
        assert_eq!(p.nickname_prefix, "Bot Edicion");
        assert_eq!(p.rate_limit_cmds_per_sec, 4);
        assert_eq!(p.probe_concurrency, 3);
        assert!(p.protected_server_groups.is_empty());
    }

    #[test]
    fn validate_rechaza_valores_fuera_de_rango() {
        let casos: [(&str, Profile); 7] = [
            (
                "host vacío",
                Profile {
                    host: String::new(),
                    ..perfil_valido()
                },
            ),
            (
                "puerto 0",
                Profile {
                    port: 0,
                    ..perfil_valido()
                },
            ),
            (
                "rate 0",
                Profile {
                    rate_limit_cmds_per_sec: 0,
                    ..perfil_valido()
                },
            ),
            (
                "rate 21",
                Profile {
                    rate_limit_cmds_per_sec: 21,
                    ..perfil_valido()
                },
            ),
            (
                "probes 0",
                Profile {
                    probe_concurrency: 0,
                    ..perfil_valido()
                },
            ),
            (
                "probes 9",
                Profile {
                    probe_concurrency: 9,
                    ..perfil_valido()
                },
            ),
            (
                "prefijo de 21 caracteres",
                Profile {
                    nickname_prefix: "x".repeat(21),
                    ..perfil_valido()
                },
            ),
        ];
        for (descripcion, perfil) in &casos {
            let perfiles = perfiles_con_uno("local", perfil.clone());
            let err = perfiles.validate().expect_err(descripcion);
            match err {
                ProfileError::Invalid { profile, message } => {
                    assert_eq!(profile, "local");
                    assert!(!message.is_empty());
                }
                otro => panic!("{descripcion}: error inesperado: {otro}"),
            }
        }
    }

    #[test]
    fn validate_acepta_valores_validos_y_limites() {
        let casos = [
            perfil_valido(),
            Profile {
                host: "a".to_string(),
                port: 1,
                ..perfil_valido()
            },
            Profile {
                host: "a".to_string(),
                port: 65535,
                ..perfil_valido()
            },
            Profile {
                rate_limit_cmds_per_sec: 1,
                ..perfil_valido()
            },
            Profile {
                rate_limit_cmds_per_sec: 20,
                ..perfil_valido()
            },
            Profile {
                probe_concurrency: 1,
                ..perfil_valido()
            },
            Profile {
                probe_concurrency: 8,
                ..perfil_valido()
            },
            Profile {
                // 20 caracteres contados por chars (unicode), el máximo exacto.
                nickname_prefix: "ñ".repeat(20),
                ..perfil_valido()
            },
        ];
        for perfil in casos {
            let perfiles = perfiles_con_uno("local", perfil);
            perfiles.validate().expect("valores válidos");
        }
    }

    #[test]
    fn roundtrip_guardar_y_cargar_es_identico() {
        let mut originales: Profiles = toml::from_str(&toml_valido()).expect("válido");
        originales
            .profiles
            .insert("minimo".to_string(), perfil_valido());
        let tmp = TempDir::nuevo("roundtrip");
        // Subdirectorio inexistente a propósito: save() debe crear los padres.
        let ruta = tmp.ruta("datos").join("profiles.toml");
        Profiles::save(&ruta, &originales).expect("guardar");
        let cargados = Profiles::load(&ruta).expect("recargar");
        // Profile no deriva PartialEq (modelo del brief): comparamos por Debug.
        assert_eq!(
            format!("{cargados:?}"),
            format!("{originales:?}"),
            "el roundtrip TOML debe preservar los perfiles"
        );
    }

    #[test]
    fn get_localiza_por_nombre() {
        let perfiles = toml::from_str::<Profiles>(&toml_valido()).expect("válido");
        assert!(perfiles.get("local").is_some());
        assert!(perfiles.get("missing").is_none());
    }
}
