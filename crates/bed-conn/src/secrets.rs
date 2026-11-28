//! Almacén de secretos cifrado (tarea 1.4, decisión D18).
//!
//! `AgeFileStore`: identidad admin (y cualquier secreto de perfil) cifrada
//! con `age` usando passphrase (= clave maestra de `BOT_EDICION_MASTER_KEY`,
//! resuelta por el llamador; la CLI de 1.6 es quien la lee del entorno).
//! Archivos binarios (sin armor), permisos 0600, directorios padre creados.
//!
//! SEGURIDAD: los errores solo llevan la ruta, nunca la passphrase ni el
//! contenido en claro.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use age::secrecy::SecretString;
use age::{Decryptor, Encryptor};
use thiserror::Error;

/// Errores del almacén de secretos. Ninguna variante incluye la passphrase
/// ni datos del secreto.
#[derive(Debug, Error)]
pub enum SecretError {
    #[error("secret file not found: {path}")]
    NotFound { path: PathBuf },
    /// `age` NO distingue una passphrase incorrecta de un archivo corrupto
    /// o que no sea un archivo age válido: cualquier fallo de parseo o de
    /// descifrado (MAC, cabecera, truncamiento) cae aquí. Es una limitación
    /// documentada del formato, no de esta implementación.
    #[error("wrong passphrase or corrupted secret file: {path}")]
    WrongPassphrase { path: PathBuf },
    #[error("io error on secret file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Almacén de archivos cifrados con passphrase (`age`, formato binario).
pub struct AgeFileStore;

impl AgeFileStore {
    /// Cifra `plaintext` con la passphrase y lo escribe en `path` (crea
    /// directorios padre, permisos 0600, también si el archivo preexistía).
    pub fn save(&self, path: &Path, plaintext: &[u8], passphrase: &str) -> Result<(), SecretError> {
        let path = path.to_owned();
        let encryptor = Encryptor::with_user_passphrase(SecretString::from(passphrase.to_owned()));
        let mut ciphertext = Vec::new();
        let mut writer = encryptor
            .wrap_output(&mut ciphertext)
            .map_err(|e| SecretError::Io {
                path: path.clone(),
                source: e,
            })?;
        writer.write_all(plaintext).map_err(|e| SecretError::Io {
            path: path.clone(),
            source: e,
        })?;
        // Obligatorio: sin `finish` el archivo queda truncado y no descifra.
        writer.finish().map_err(|e| SecretError::Io {
            path: path.clone(),
            source: e,
        })?;

        write_private(&path, &ciphertext)
    }

    /// Lee y descifra el archivo `path` con la passphrase.
    ///
    /// Fallo de lectura inexistente → [`SecretError::NotFound`]; cualquier
    /// fallo durante el descifrado → [`SecretError::WrongPassphrase`] (ver
    /// la nota del formato en esa variante).
    pub fn load(&self, path: &Path, passphrase: &str) -> Result<Vec<u8>, SecretError> {
        let path = path.to_owned();
        let ciphertext = fs::read(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SecretError::NotFound { path: path.clone() },
            _ => SecretError::Io {
                path: path.clone(),
                source: e,
            },
        })?;

        let decryptor = Decryptor::new(&ciphertext[..])
            .map_err(|_| SecretError::WrongPassphrase { path: path.clone() })?;
        let mut reader = decryptor
            .decrypt(std::iter::once(
                &age::scrypt::Identity::new(SecretString::from(passphrase.to_owned())) as _,
            ))
            .map_err(|_| SecretError::WrongPassphrase { path: path.clone() })?;
        let mut plaintext = Vec::new();
        reader
            .read_to_end(&mut plaintext)
            .map_err(|_| SecretError::WrongPassphrase { path })?;
        Ok(plaintext)
    }
}

/// Escritura privada: mkdir -p del padre, open con mode 0600 y chmod 0600
/// posterior por si el archivo preexistía con permisos más laxos (mismo
/// patrón que `identity::write_private`; duplicada a propósito para que
/// cada módulo sea autocontenido).
fn write_private(path: &Path, data: &[u8]) -> Result<(), SecretError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| SecretError::Io {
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
            .map_err(|e| SecretError::Io {
                path: path.to_owned(),
                source: e,
            })?;
        let mut perms = fs::metadata(path)
            .map_err(|e| SecretError::Io {
                path: path.to_owned(),
                source: e,
            })?
            .permissions();
        perms.set_mode(0o600);
        fs::set_permissions(path, perms).map_err(|e| SecretError::Io {
            path: path.to_owned(),
            source: e,
        })?;
    }
    #[cfg(not(unix))]
    {
        fs::write(path, data).map_err(|e| SecretError::Io {
            path: path.to_owned(),
            source: e,
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::identity::test_util::{LogBuffer, TempDir, capture_logs};
    use super::*;

    /// Marcas distintivas para el test de higiene de logs.
    const CANARY_PLAINTEXT: &[u8] = b"CANARY-SECRET-9f1c payload";
    const CANARY_PASSPHRASE: &str = "CANARY-PASSPHRASE-4b2d";

    fn store() -> AgeFileStore {
        AgeFileStore
    }

    #[test]
    fn save_load_roundtrip() {
        let dir = TempDir::new("secrets-roundtrip");
        let path = dir.path().join("nested").join("identity.age");
        let plaintext = b"identidad admin en claro";

        store()
            .save(&path, plaintext, "master-key-1")
            .expect("save");
        let loaded = store().load(&path, "master-key-1").expect("load");
        assert_eq!(loaded, plaintext);
    }

    #[test]
    fn roundtrip_4kb_payload() {
        let dir = TempDir::new("secrets-4kb");
        let path = dir.path().join("big.age");
        // 4 KB deterministas (no aleatorio: el test debe ser reproducible).
        let plaintext: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();

        store()
            .save(&path, &plaintext, "master-key-1")
            .expect("save");
        let loaded = store().load(&path, "master-key-1").expect("load");
        assert_eq!(loaded, plaintext);
    }

    #[test]
    fn wrong_passphrase_maps_to_wrong_passphrase_error() {
        let dir = TempDir::new("secrets-wrongpass");
        let path = dir.path().join("identity.age");
        store().save(&path, b"data", "correct-key").expect("save");

        let err = store().load(&path, "WRONG-key").expect_err("must fail");
        assert!(matches!(err, SecretError::WrongPassphrase { .. }));
    }

    #[test]
    fn corrupted_ciphertext_maps_to_wrong_passphrase_error() {
        let dir = TempDir::new("secrets-corrupt");
        let path = dir.path().join("identity.age");
        store().save(&path, b"data", "key").expect("save");

        // Corromper el centro del archivo: age no distingue esto de una
        // passphrase incorrecta (ver doc de la variante).
        let mut bytes = fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xff;
        fs::write(&path, &bytes).unwrap();

        let err = store().load(&path, "key").expect_err("must fail");
        assert!(matches!(err, SecretError::WrongPassphrase { .. }));
    }

    #[test]
    fn non_age_file_maps_to_wrong_passphrase_error() {
        let dir = TempDir::new("secrets-nonage");
        let path = dir.path().join("not-age.age");
        fs::write(&path, b"definitely not an age file").unwrap();

        let err = store().load(&path, "key").expect_err("must fail");
        assert!(matches!(err, SecretError::WrongPassphrase { .. }));
    }

    #[test]
    fn missing_file_is_not_found_error() {
        let dir = TempDir::new("secrets-missing");
        let path = dir.path().join("nope.age");
        let err = store().load(&path, "key").expect_err("must fail");
        assert!(matches!(err, SecretError::NotFound { .. }));
    }

    #[test]
    #[cfg(unix)]
    fn saved_file_has_0600_mode_even_if_preexisting() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("secrets-perms");
        let path = dir.path().join("identity.age");

        store().save(&path, b"data", "key").expect("save");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        store().save(&path, b"data", "key").expect("resave");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// Higiene de logs (requisito del plan 1.4): guardar y cargar un
    /// secreto con marcas distintivas no puede volcar ni el plaintext ni
    /// la passphrase a los logs de `tracing`.
    #[test]
    fn log_hygiene_no_plaintext_nor_passphrase_in_captured_logs() {
        let buffer = LogBuffer::new();
        capture_logs(&buffer, || {
            let dir = TempDir::new("secrets-logs");
            let path = dir.path().join("identity.age");

            store()
                .save(&path, CANARY_PLAINTEXT, CANARY_PASSPHRASE)
                .expect("save");
            let loaded = store().load(&path, CANARY_PASSPHRASE).expect("load");
            assert_eq!(loaded, CANARY_PLAINTEXT);
        });

        let logs = buffer.contents();
        let plaintext = String::from_utf8_lossy(CANARY_PLAINTEXT);
        assert!(
            !logs.contains(plaintext.as_ref()),
            "plaintext leaked to logs"
        );
        assert!(
            !logs.contains(CANARY_PASSPHRASE),
            "passphrase leaked to logs"
        );
        // Y por si acaso, tampoco la porción distintiva aislada.
        assert!(!logs.contains("CANARY-SECRET-9f1c"));
        assert!(!logs.contains("CANARY-PASSPHRASE-4b2d"));
    }
}
