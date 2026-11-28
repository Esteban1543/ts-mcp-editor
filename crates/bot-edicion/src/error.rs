//! Errores de la CLI (tarea 1.6): un solo tipo de salida con `thiserror`.
//!
//! Las variantes envuelven los errores de los crates base (perfiles 1.5,
//! secretos/identidades 1.4); el Display de cada uno ya es humano y sin
//! secretos (contrato de esas tareas). Los errores de flujo (conexión,
//! enrolamiento, entrada del usuario) van como `Message` con contexto.

use bed_conn::identity::IdentityError;
use bed_conn::secrets::SecretError;

use crate::profiles::ProfileError;

#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// Error de flujo con contexto (conexión, enrolamiento, entrada).
    #[error("{0}")]
    Message(String),
    /// Perfiles: carga/guardado/validación de `profiles.toml`.
    #[error("{0}")]
    Profile(#[from] ProfileError),
    /// Identidad: crear/importar/exportar.
    #[error("{0}")]
    Identity(#[from] IdentityError),
    /// Secretos cifrados (age).
    #[error("{0}")]
    Secret(#[from] SecretError),
    /// E/S del sistema de archivos.
    #[error("error de E/S: {0}")]
    Io(#[from] std::io::Error),
}
