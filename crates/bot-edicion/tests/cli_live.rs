//! Tests EN VIVO del flujo completo de enrolamiento (tarea 1.6) contra el
//! fixture TeaSpeak local (`teaspeak:9987`, servicio compose). DESTRUCTIVO
//! permitido: consume la privilege key (una sola vez).
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! # host: fixture limpio + token NUEVO (el valor no se muestra aquí)
//! scripts/ts-reset.sh
//! # dev: la key pasa por -e; BOT_EDICION_MASTER_KEY llega por env_file (.env)
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_PRIVILEGE_KEY="<token>" dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1
//! ```
//!
//! * `--test-threads=1`: todos los tests comparten el fixture y la key.
//! * Sin `BOT_EDICION_PRIVILEGE_KEY` (o sin `BOT_EDICION_MASTER_KEY`) en el
//!   entorno, el test se SALTAN con el motivo impreso.
//! * Cada ciclo usa SU data dir temporal único (`BOT_EDICION_DATA_DIR`).
//! * La export string capturada (paso import) es material privado: se
//!   escribe a un archivo temporal 0600 y JAMÁS se imprime en el test.
#![cfg(feature = "live")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;

const PRIVILEGE_KEY_ENV: &str = "BOT_EDICION_PRIVILEGE_KEY";
const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";

/// Directorio temporal único, borrado al soltar (también si hay pánico).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("el reloj del sistema avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-live-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("crear directorio temporal");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// `true` si la variable existe y no es vacía.
fn hay_env(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// Requisitos del entorno para los tests live; `None` = saltar con motivo.
fn requisitos() -> Option<()> {
    if !hay_env(PRIVILEGE_KEY_ENV) {
        println!(
            "SKIP: {PRIVILEGE_KEY_ENV} no está definida: los tests live consumen la key de \
             un fixture recién reiniciado (scripts/ts-reset.sh); pasa el token con \
             `docker compose run --rm -e {PRIVILEGE_KEY_ENV}=… dev …`"
        );
        return None;
    }
    if !hay_env(MASTER_KEY_ENV) {
        println!(
            "SKIP: {MASTER_KEY_ENV} no está definida: enroll necesita la passphrase age \
             para cifrar la identidad (env_file del compose)"
        );
        return None;
    }
    Some(())
}

/// Binario CLI: la key y la master key VIENEN del entorno del contenedor.
fn cmd(data_dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("bot-edicion").expect("binario bot-edicion");
    cmd.env("BOT_EDICION_DATA_DIR", data_dir);
    cmd
}

fn stdout_de(assert: &assert_cmd::assert::Assert) -> String {
    String::from_utf8_lossy(&assert.get_output().stdout).to_string()
}

/// Ciclo completo (una sola función para garantizar el orden y un único
/// consumo de la key):
///
/// 1. `enroll` fresco → identity.age 0600 → protegidos G2 = sgid otorgado;
/// 2. `profile test` verde (reconexión con persistencia del grupo admin);
/// 3. `identity export` → enrolar un SEGUNDO perfil con `--import-identity`
///    (la key ya está consumida: ejercita el camino 3857 "ya usada");
/// 4. `profile test` verde para el segundo perfil.
#[test]
fn enroll_import_y_profile_test_e2e() {
    if requisitos().is_none() {
        return;
    }
    let dir = TempDir::new("e2e");

    // ---- 1. enroll del perfil principal (identidad FRESCA, key del env)
    let assert = cmd(dir.path())
        .args([
            "enroll",
            "--profile",
            "e2e-main",
            "--host",
            "teaspeak",
            "--port",
            "9987",
        ])
        .assert()
        .success();
    let enroll_out = stdout_de(&assert);
    assert!(
        enroll_out.contains("Server Admin"),
        "el resumen debe listar los grupos otorgados con nombre:\n{enroll_out}"
    );
    assert!(
        enroll_out.contains("error id=0"),
        "la key debe aceptarse (id=0) en un fixture recién reseteado:\n{enroll_out}"
    );

    // identity.age existe con 0600
    let identity_path = dir
        .path()
        .join("profiles")
        .join("e2e-main")
        .join("identity.age");
    let meta = fs::metadata(&identity_path).expect("identity.age tras enroll");
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o600,
        "identity.age debe quedar 0600"
    );

    // profiles.toml con el sgid otorgado en protected_server_groups (G2)
    let text = fs::read_to_string(dir.path().join("profiles.toml")).expect("profiles.toml");
    let tabla: toml::Table = toml::from_str(&text).expect("TOML válido");
    let protegidos = tabla["profiles"]["e2e-main"]["protected_server_groups"]
        .as_array()
        .expect("array protegidos")
        .iter()
        .map(|v| v.as_integer().expect("entero"))
        .collect::<Vec<_>>();
    assert_eq!(
        protegidos,
        vec![9],
        "los otorgados por la key deben quedar protegidos (G2): {text}"
    );

    // ---- 2. profile test verde: reconexión + grupo admin persistente
    let assert = cmd(dir.path())
        .args(["profile", "test", "e2e-main"])
        .assert()
        .success();
    let test_out = stdout_de(&assert);
    assert!(
        test_out.contains("Server Admin"),
        "profile test debe ver el grupo admin:\n{test_out}"
    );
    assert!(
        test_out.contains("Connected"),
        "profile test debe reportar estado Connected:\n{test_out}"
    );

    // ---- 3. import-identity: exportar la identidad enrollada y enrolar un
    //         SEGUNDO perfil con ella (la key ya consumida → camino 3857).
    let assert = cmd(dir.path())
        .args(["identity", "export", "--profile", "e2e-main"])
        .assert()
        .success();
    let export = String::from_utf8_lossy(&assert.get_output().stdout).to_string();
    assert!(
        export.starts_with("counterV") || export.trim().contains('V'),
        "la export debe ser una export string TS3 (counterV…)"
    );
    assert_eq!(
        export.lines().count(),
        1,
        "identity export debe imprimir SOLO la export string"
    );
    // Material privado: a un archivo temporal 0600, sin imprimirlo jamás.
    let import_path = dir.path().join("import-source.identity.txt");
    fs::write(&import_path, export.trim()).expect("escribir export para import");
    fs::set_permissions(&import_path, fs::Permissions::from_mode(0o600))
        .expect("0600 en el export temporal");

    let assert = cmd(dir.path())
        .args([
            "enroll",
            "--profile",
            "e2e-import",
            "--host",
            "teaspeak",
            "--port",
            "9987",
        ])
        .arg("--import-identity")
        .arg(&import_path)
        .assert()
        .success();
    let import_out = stdout_de(&assert);
    assert!(
        import_out.contains("YA FUE USADA"),
        "la key ya consumida debe informarse con claridad (3857):\n{import_out}"
    );
    assert!(
        import_out.contains("Server Admin"),
        "el perfil importado debe verificar su grupo admin:\n{import_out}"
    );

    // ---- 4. profile test verde para el segundo perfil
    let assert = cmd(dir.path())
        .args(["profile", "test", "e2e-import"])
        .assert()
        .success();
    let test_out = stdout_de(&assert);
    assert!(
        test_out.contains("Server Admin") && test_out.contains("Connected"),
        "profile test del perfil importado debe ser verde:\n{test_out}"
    );
}
