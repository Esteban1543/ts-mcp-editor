//! Tests OFFLINE de la CLI (tarea 1.6): sin red, con `BOT_EDICION_DATA_DIR`
//! apuntando a directorios temporales únicos. Cada test ejecuta el binario
//! real con assert_cmd. Los tests EN VIVO viven en `cli_live.rs`
//! (`--features live`, contra el fixture TeaSpeak local).
//!
//! 0.4.0: además del token Bearer, las envs nuevas del HTTP
//! (`BOT_EDICION_HTTPS_ONLY`, `BOT_EDICION_TRUSTED_PROXIES`,
//! `BOT_EDICION_PORT`) se limpian en `cmd()` para no heredarlas del
//! contenedor.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;

/// Directorio temporal único, borrado al soltar (también si hay pánico).
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("el reloj del sistema avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-cli-{tag}-{}-{nanos}",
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

/// Binario CLI con las variables de entorno de secretos limpias: los tests
/// offline no dependen del entorno del contenedor (.env vía env_file).
/// NUEVO Command en cada llamada: `args()` ACUMULA en el mismo objeto.
fn cmd() -> Command {
    let mut cmd = Command::cargo_bin("bot-edicion").expect("binario bot-edicion");
    cmd.env_remove("BOT_EDICION_PRIVILEGE_KEY")
        .env_remove("BOT_EDICION_MASTER_KEY")
        // El token Bearer y las envs del HTTP (0.4.0) también fuera: los
        // tests del camino SIN auth (health 401/200) y los de validación de
        // arranque no deben heredarlas del contenedor.
        .env_remove("BOT_EDICION_HTTP_TOKEN")
        .env_remove("BOT_EDICION_HTTPS_ONLY")
        .env_remove("BOT_EDICION_TRUSTED_PROXIES")
        .env_remove("BOT_EDICION_PORT");
    cmd
}

/// Directorio temporal único; construye Commands con el data dir apuntando a él.
fn cmd_con_datos(tag: &str) -> (TempDir, impl Fn() -> Command) {
    let dir = TempDir::new(tag);
    let ruta = dir.path().to_path_buf();
    let cli = move || {
        let mut cmd = cmd();
        cmd.env("BOT_EDICION_DATA_DIR", &ruta);
        cmd
    };
    (dir, cli)
}

/// profiles.toml mínimo para los tests de ficheros.
fn escribir_profiles(dir: &Path, contenido: &str) {
    fs::write(dir.join("profiles.toml"), contenido).expect("escribir profiles.toml");
}

#[test]
fn help_general_y_de_cada_subcommand() {
    let casos: [&[&str]; 10] = [
        &["--help"],
        &["enroll", "--help"],
        &["profile", "--help"],
        &["profile", "list", "--help"],
        &["profile", "test", "--help"],
        &["profile", "set-nickname", "--help"],
        &["identity", "export", "--help"],
        &["protect", "add", "--help"],
        &["protect", "list", "--help"],
        &["health", "--help"],
    ];
    for args in casos {
        cmd().args(args).assert().success();
    }
}

/// D7: la privilege key solo por env o stdin; el help de enroll NO puede
/// ofrecer ninguna flag para ella.
#[test]
fn enroll_no_tiene_argumento_para_la_key() {
    let output = cmd().args(["enroll", "--help"]).assert().success();
    let stdout = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    for flag in ["--token", "--key", "--privilege-key"] {
        assert!(
            !stdout.contains(flag),
            "el help de enroll no debe ofrecer {flag}; salida:\n{stdout}"
        );
    }
    assert!(
        stdout.contains("--import-identity"),
        "el help debe documentar --import-identity; salida:\n{stdout}"
    );
}

/// Enroll nuevo sin key en env y con stdin vacío/cerrado: error limpio que
/// menciona la variable de entorno (y sin tocar la red: la key se resuelve
/// ANTES de conectar).
#[test]
fn enroll_sin_key_y_stdin_vacio_falla_limpio() {
    let (_dir, cli) = cmd_con_datos("enroll-sin-key");
    cli()
        .args([
            "enroll",
            "--profile",
            "t",
            "--host",
            "teaspeak",
            "--port",
            "9987",
        ])
        .write_stdin("")
        .assert()
        .failure()
        .stderr(contains("BOT_EDICION_PRIVILEGE_KEY"));
}

/// Un export TS3 inválido se rechaza antes de conectar (y sin key: da igual,
/// la identidad se parsea primero).
#[test]
fn enroll_con_import_identity_invalida_falla_limpio() {
    let (dir, cli) = cmd_con_datos("import-invalida");
    let path = dir.path().join("no-es-una-identidad.txt");
    fs::write(&path, "esto no es counterV<clave>").expect("escribir fixture");
    cli()
        .args(["enroll", "--profile", "x", "--host", "h", "--port", "1"])
        .arg("--import-identity")
        .arg(&path)
        .assert()
        .failure()
        .stderr(contains("no es una identidad TS3 válida"));
}

#[test]
fn profile_test_de_perfil_inexistente_falla() {
    let (_dir, cli) = cmd_con_datos("test-fantasma");
    cli()
        .args(["profile", "test", "fantasma"])
        .assert()
        .failure()
        .stderr(contains("fantasma"));
}

/// Sin BOT_EDICION_MASTER_KEY no se puede descifrar: el error menciona la
/// variable (perfil + identity.age presentes para llegar hasta ahí).
#[test]
fn identity_export_sin_master_key_menciona_la_variable() {
    let (dir, cli) = cmd_con_datos("export-sin-key");
    fs::create_dir_all(dir.path().join("profiles").join("p")).expect("crear dir");
    escribir_profiles(dir.path(), "[profiles.p]\nhost = \"h\"\nport = 1\n");
    fs::write(
        dir.path().join("profiles").join("p").join("identity.age"),
        b"no-es-un-archivo-age",
    )
    .expect("escribir identity.age");
    cli()
        .args(["identity", "export", "--profile", "p"])
        .assert()
        .failure()
        .stderr(contains("BOT_EDICION_MASTER_KEY"));
}

/// protect add → list → remove, con relectura del TOML (roundtrip real sobre
/// un data dir temporal).
#[test]
fn protect_roundtrip_en_data_dir_temporal() {
    let (dir, cli) = cmd_con_datos("protect");
    escribir_profiles(
        dir.path(),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
    );

    cli()
        .args(["protect", "add", "local", "9", "6"])
        .assert()
        .success();
    cli()
        .args(["protect", "list", "local"])
        .assert()
        .success()
        .stdout(contains("9").and(contains("6")));

    cli()
        .args(["protect", "remove", "local", "6"])
        .assert()
        .success();

    let text = fs::read_to_string(dir.path().join("profiles.toml")).expect("releer");
    let tabla: toml::Table = toml::from_str(&text).expect("TOML válido");
    let protegidos = tabla["profiles"]["local"]["protected_server_groups"]
        .as_array()
        .expect("array protegidos");
    let valores: Vec<i64> = protegidos
        .iter()
        .map(|v| v.as_integer().expect("entero"))
        .collect();
    assert_eq!(valores, vec![9], "remove dejó solo el 9: {text}");
}

/// protect sobre un perfil que no existe: error claro.
#[test]
fn protect_add_a_perfil_inexistente_falla() {
    let (dir, cli) = cmd_con_datos("protect-fantasma");
    escribir_profiles(dir.path(), "[profiles.local]\nhost = \"h\"\nport = 1\n");
    cli()
        .args(["protect", "add", "fantasma", "6"])
        .assert()
        .failure()
        .stderr(contains("fantasma"));
}

/// profile list muestra la tabla y profile remove quita la entrada.
#[test]
fn profile_list_y_remove_roundtrip() {
    let (dir, cli) = cmd_con_datos("list-remove");
    escribir_profiles(
        dir.path(),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n\n[profiles.otro]\nhost = \"x\"\nport = 2\n",
    );

    cli()
        .args(["profile", "list"])
        .assert()
        .success()
        .stdout(contains("local").and(contains("teaspeak:9987")));

    cli().args(["profile", "remove", "otro"]).assert().success();
    let text = fs::read_to_string(dir.path().join("profiles.toml")).expect("releer");
    let tabla: toml::Table = toml::from_str(&text).expect("TOML válido");
    assert!(
        tabla["profiles"].get("otro").is_none(),
        "'otro' debe haber desaparecido: {text}"
    );
    assert!(
        tabla["profiles"].get("local").is_some(),
        "local sigue: {text}"
    );
}

// ---- profile set-nickname (prefijo de nickname persistente, D9) ----

/// set-nickname actualiza nickname_prefix en el fichero, conserva el resto del
/// perfil y de los demás perfiles, y avisa de que hay que reiniciar el
/// servicio (docker restart) para aplicarlo.
#[test]
fn profile_set_nickname_actualiza_el_fichero_y_avisa_de_reinicio() {
    let (dir, cli) = cmd_con_datos("set-nickname");
    escribir_profiles(
        dir.path(),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\nnickname_prefix = \"Bot Edicion\"\nrate_limit_cmds_per_sec = 6\n\n[profiles.otro]\nhost = \"x\"\nport = 2\n",
    );

    cli()
        .args(["profile", "set-nickname", "local", "Guardian"])
        .assert()
        .success()
        .stdout(
            contains("Guardian")
                .and(contains("Guardian (EDITOR)"))
                .and(contains("docker restart")),
        );

    let text = fs::read_to_string(dir.path().join("profiles.toml")).expect("releer");
    let tabla: toml::Table = toml::from_str(&text).expect("TOML válido");
    let local = &tabla["profiles"]["local"];
    assert_eq!(
        local["nickname_prefix"].as_str(),
        Some("Guardian"),
        "prefijo actualizado: {text}"
    );
    assert_eq!(
        local["rate_limit_cmds_per_sec"].as_integer(),
        Some(6),
        "el resto del perfil queda intacto: {text}"
    );
    assert_eq!(
        local["host"].as_str(),
        Some("teaspeak"),
        "el host queda intacto: {text}"
    );
    assert!(
        tabla["profiles"].get("otro").is_some(),
        "los demás perfiles siguen: {text}"
    );
}

/// set-nickname sobre un perfil que no existe: error claro.
#[test]
fn profile_set_nickname_de_perfil_inexistente_falla() {
    let (dir, cli) = cmd_con_datos("set-nickname-fantasma");
    escribir_profiles(dir.path(), "[profiles.local]\nhost = \"h\"\nport = 1\n");
    cli()
        .args(["profile", "set-nickname", "fantasma", "Nuevo"])
        .assert()
        .failure()
        .stderr(contains("fantasma"));
}

/// Prefijo vacío: rechazado sin tocar el fichero.
#[test]
fn profile_set_nickname_vacio_falla() {
    let (dir, cli) = cmd_con_datos("set-nickname-vacio");
    escribir_profiles(dir.path(), "[profiles.local]\nhost = \"h\"\nport = 1\n");
    cli()
        .args(["profile", "set-nickname", "local", ""])
        .assert()
        .failure()
        .stderr(contains("vacío"));
}

/// Prefijo de 21 caracteres: la validación existente del modelo lo rechaza.
#[test]
fn profile_set_nickname_de_21_caracteres_falla_la_validacion() {
    let (dir, cli) = cmd_con_datos("set-nickname-largo");
    escribir_profiles(dir.path(), "[profiles.local]\nhost = \"h\"\nport = 1\n");
    cli()
        .args(["profile", "set-nickname", "local", &"x".repeat(21)])
        .assert()
        .failure()
        .stderr(contains("demasiado largo"));
}

/// El límite cuenta CARACTERES, no bytes: 20 'ñ' (40 bytes) caben y 21 no.
#[test]
fn profile_set_nickname_cuenta_caracteres_no_bytes() {
    let (dir, cli) = cmd_con_datos("set-nickname-multibyte");
    escribir_profiles(dir.path(), "[profiles.local]\nhost = \"h\"\nport = 1\n");
    cli()
        .args(["profile", "set-nickname", "local", &"ñ".repeat(20)])
        .assert()
        .success();
    let text = fs::read_to_string(dir.path().join("profiles.toml")).expect("releer");
    let tabla: toml::Table = toml::from_str(&text).expect("TOML válido");
    assert_eq!(
        tabla["profiles"]["local"]["nickname_prefix"].as_str(),
        Some("ñ".repeat(20).as_str()),
        "20 'ñ' deben caber (40 bytes): {text}"
    );
    cli()
        .args(["profile", "set-nickname", "local", &"ñ".repeat(21)])
        .assert()
        .failure()
        .stderr(contains("demasiado largo"));
}

// ---- health (tarea 6.1: chequeo de vida para el healthcheck de compose) ----

/// Arranca un mini-servidor TCP en 127.0.0.1:0 que responde `respuesta` sin
/// leer la petición y cierra. Devuelve (puerto, JoinHandle del hilo).
fn mini_servidor(respuesta: &'static [u8]) -> (u16, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hilo = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut stream = stream;
        use std::io::Write as _;
        stream.write_all(respuesta).expect("escribir respuesta");
        // drop: cierra la conexión (el healthcheck ya habrá leído la línea).
    });
    (port, hilo)
}

/// Con auth opcional el 401 ya NO es señal de vida: sólo un 200 con
/// `result` JSON-RPC vale (el chequeo hace un initialize completo SIN auth).
#[test]
fn health_falla_con_un_401() {
    let (port, servidor) = mini_servidor(
        b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer realm=\"bot-edicion\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    );
    let (_dir, cli) = cmd_con_datos("health-401");
    cli()
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .failure()
        .stderr(contains("401"));
    servidor.join().expect("hilo del mini-servidor");
}

/// Un 200 con `result` JSON-RPC (initialize completo) es señal de vida.
#[test]
fn health_acepta_un_200_con_result_jsonrpc() {
    let body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"bot-edicion","version":"0.1.0"}}}"#;
    let respuesta = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let respuesta = respuesta.into_bytes();
    let hilo = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        let mut stream = stream;
        use std::io::Write as _;
        stream.write_all(&respuesta).expect("escribir respuesta");
        // drop: cierra la conexión (el healthcheck lee hasta el EOF).
    });
    let (_dir, cli) = cmd_con_datos("health-200");
    let output = cli()
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    hilo.join().expect("hilo del mini-servidor");
    let stdout = String::from_utf8_lossy(&output).to_string();
    assert!(
        stdout.contains("200") && stdout.contains("result"),
        "la línea de éxito debe mencionar el initialize: {stdout}"
    );
}

/// Un servidor que acepta la conexión y cierra SIN responder HTTP no es
/// señal de vida: el chequeo falla con su motivo.
#[test]
fn health_falla_si_cierra_sin_respuesta_http() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let closer = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept");
        drop(stream); // cerrar sin responder
    });
    cmd()
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .failure()
        .stderr(contains("health"));
    closer.join().expect("hilo del closer");
}

/// Sin proceso escuchando (conexión rechazada, inmediata): exit 1 con motivo.
/// El healthcheck de compose convierte esto en unhealthy.
#[test]
fn health_falla_si_no_hay_proceso() {
    cmd()
        .args(["health", "--url", "http://127.0.0.1:1/mcp"])
        .assert()
        .failure()
        .stderr(contains("health"));
}

/// Mini-servidor que EXIGE `Authorization: Bearer <esperado>` (MAJOR-1):
/// lee la petición completa y responde 200 + result JSON-RPC sólo si la
/// cabecera coincide (401 en caso contrario). Devuelve (puerto, hilo que
/// confirma si vio el Bearer correcto).
fn mini_servidor_con_bearer(esperado: &'static str) -> (u16, std::thread::JoinHandle<bool>) {
    let ok_body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
    let ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
        ok_body.len()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hilo = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).expect("leer la petición");
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let autorizado = request
            .lines()
            .any(|line| line.eq_ignore_ascii_case(&format!("Authorization: Bearer {esperado}")));
        if autorizado {
            stream.write_all(ok.as_bytes()).expect("responder 200");
        } else {
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("responder 401");
        }
        autorizado
    });
    (port, hilo)
}

/// Con `BOT_EDICION_HTTP_TOKEN` en la env, el healthcheck ENVÍA el Bearer
/// (MAJOR-1): un servidor que lo exige responde 200 con el valor correcto
/// (éxito) y 401 con un valor erróneo (fallo). El valor del token jamás
/// aparece en stdout/stderr.
#[test]
fn health_envia_el_bearer_de_la_env_cuando_existe() {
    const TOKEN: &str = "secreto-health-bearer-1";

    // Token CORRECTO → el server ve el Bearer y responde 200 → success.
    let (port, servidor) = mini_servidor_con_bearer(TOKEN);
    let (_dir, cli) = cmd_con_datos("health-bearer-ok");
    let output = cli()
        .env("BOT_EDICION_HTTP_TOKEN", TOKEN)
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        servidor.join().expect("hilo del mini-servidor"),
        "el server debió ver el Bearer correcto"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("200"), "éxito menciona el 200: {stdout}");
    assert!(
        !stdout.contains(TOKEN) && !String::from_utf8_lossy(&output.stderr).contains(TOKEN),
        "el valor del token jamás se imprime: {stdout}"
    );

    // Token ERRÓNEO → 401 → failure, sin filtrar el valor por stderr.
    let (port, servidor) = mini_servidor_con_bearer(TOKEN);
    let (_dir, cli) = cmd_con_datos("health-bearer-mal");
    let output = cli()
        .env("BOT_EDICION_HTTP_TOKEN", "otro-valor-malo")
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .failure()
        .stderr(contains("401"))
        .get_output()
        .clone();
    assert!(
        !servidor.join().expect("hilo del mini-servidor"),
        "el server debió rechazar el Bearer incorrecto"
    );
    let texto = format!(
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !texto.contains(TOKEN) && !texto.contains("otro-valor-malo"),
        "ningún valor de token en la salida: {texto}"
    );
}

/// Mini-servidor que exige Bearer Y `X-Forwarded-Proto: https` (0.4.0):
/// responde 200 sólo si AMBAS cabeceras llegan. Devuelve (puerto, hilo que
/// confirma si vio las dos).
fn mini_servidor_con_bearer_y_xfp(esperado: &'static str) -> (u16, std::thread::JoinHandle<bool>) {
    let ok_body = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26"}}"#;
    let ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
        ok_body.len()
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let hilo = std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).expect("leer la petición");
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let bearer = request
            .lines()
            .any(|line| line.eq_ignore_ascii_case(&format!("Authorization: Bearer {esperado}")));
        let xfp = request
            .lines()
            .any(|line| line.eq_ignore_ascii_case("X-Forwarded-Proto: https"));
        if bearer && xfp {
            stream.write_all(ok.as_bytes()).expect("responder 200");
        } else {
            stream
                .write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .expect("responder 403");
        }
        bearer && xfp
    });
    (port, hilo)
}

/// Con `BOT_EDICION_HTTPS_ONLY=true` el healthcheck ENVÍA
/// `X-Forwarded-Proto: https` (0.4.0): un servidor en ese modo responde 200.
#[test]
fn health_con_https_only_envia_x_forwarded_proto() {
    const TOKEN: &str = "secreto-health-https-only-1";

    let (port, servidor) = mini_servidor_con_bearer_y_xfp(TOKEN);
    let (_dir, cli) = cmd_con_datos("health-xfp-ok");
    cli()
        .env("BOT_EDICION_HTTP_TOKEN", TOKEN)
        .env("BOT_EDICION_HTTPS_ONLY", "true")
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .success();
    assert!(
        servidor.join().expect("hilo del mini-servidor"),
        "el server debió ver Bearer + XFP https"
    );

    // Sin la env de https-only NO se envía la cabecera (comportamiento 0.3.x).
    let (port, servidor) = mini_servidor_con_bearer(TOKEN);
    let (_dir, cli) = cmd_con_datos("health-sin-xfp");
    cli()
        .env("BOT_EDICION_HTTP_TOKEN", TOKEN)
        .env_remove("BOT_EDICION_HTTPS_ONLY")
        .args(["health", "--url", &format!("http://127.0.0.1:{port}/mcp")])
        .assert()
        .success();
    assert!(
        servidor.join().expect("hilo del mini-servidor"),
        "sin https-only basta el Bearer"
    );
}

/// Sin `--url`, `health` apunta a `127.0.0.1:<BOT_EDICION_PORT>` (0.4.0):
/// un mini-servidor en el puerto de la env recibe el sondeo.
#[test]
fn health_default_apunta_al_puerto_de_la_env() {
    const TOKEN: &str = "secreto-health-puerto-env-1";
    let (port, servidor) = mini_servidor_con_bearer(TOKEN);
    let (_dir, cli) = cmd_con_datos("health-puerto-env");
    cli()
        .env("BOT_EDICION_HTTP_TOKEN", TOKEN)
        .env("BOT_EDICION_PORT", port.to_string())
        .args(["health"])
        .assert()
        .success();
    assert!(
        servidor.join().expect("hilo del mini-servidor"),
        "el sondeo debió llegar al puerto de BOT_EDICION_PORT"
    );
}

// ---------------------------------------------------------------------------
// `serve` (HTTP) 0.4.0: validaciones que NIEGAN el arranque
// ---------------------------------------------------------------------------

/// Key Bearer ausente → NO arranca; error bilingüe con la env y la pista
/// `openssl rand -hex 32`.
#[test]
fn serve_sin_key_no_arranca_y_pista_openssl() {
    let (_dir, cli) = cmd_con_datos("serve-sin-key");
    cli()
        .args(["serve"])
        .env_remove("BOT_EDICION_HTTP_TOKEN")
        .assert()
        .failure()
        .stderr(contains("BOT_EDICION_HTTP_TOKEN"))
        .stderr(contains("openssl rand -hex 32"));
}

/// Key Bearer vacía o corta (< 32 tras trim) → NO arranca (menciona 32).
#[test]
fn serve_key_corta_o_vacia_no_arranca() {
    for mala in ["", "   ", "demasiado-corta"] {
        let (_dir, cli) = cmd_con_datos("serve-key-corta");
        cli()
            .args(["serve"])
            .env("BOT_EDICION_HTTP_TOKEN", mala)
            .assert()
            .failure()
            .stderr(contains("32"));
    }
}

/// `BOT_EDICION_HTTPS_ONLY` no estricto (`1`, `yes`, typos) → NO arranca.
#[test]
fn serve_https_only_invalido_no_arranca() {
    for malo in ["1", "0", "yes", "SI"] {
        let (_dir, cli) = cmd_con_datos("serve-bool-malo");
        cli()
            .args(["serve"])
            .env("BOT_EDICION_HTTP_TOKEN", "t".repeat(64))
            .env("BOT_EDICION_HTTPS_ONLY", malo)
            .assert()
            .failure()
            .stderr(contains("BOT_EDICION_HTTPS_ONLY"));
    }
}

/// `BOT_EDICION_PORT` fuera de 1..=65535 o no numérico → NO arranca.
#[test]
fn serve_puerto_invalido_no_arranca() {
    for malo in ["0", "70000", "ocho"] {
        let (_dir, cli) = cmd_con_datos("serve-puerto-malo");
        cli()
            .args(["serve"])
            .env("BOT_EDICION_HTTP_TOKEN", "t".repeat(64))
            .env("BOT_EDICION_PORT", malo)
            .assert()
            .failure()
            .stderr(contains("BOT_EDICION_PORT"));
    }
}

/// `BOT_EDICION_TRUSTED_PROXIES` con una entrada que no parsea → NO arranca.
#[test]
fn serve_proxies_invalidos_no_arrancan() {
    let (_dir, cli) = cmd_con_datos("serve-cidr-malo");
    cli()
        .args(["serve"])
        .env("BOT_EDICION_HTTP_TOKEN", "t".repeat(64))
        .env("BOT_EDICION_TRUSTED_PROXIES", "10.0.0.0/8, no-es-una-ip")
        .assert()
        .failure()
        .stderr(contains("BOT_EDICION_TRUSTED_PROXIES"));
}
