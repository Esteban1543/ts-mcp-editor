//! Tests EN VIVO del servidor MCP (tarea 5.1) contra el fixture TeaSpeak
//! local (`teaspeak:9987`) con el perfil `local` YA ENROLADO en
//! `./.data/bot-edicion/` del proyecto (identidad age descifrada con
//! `BOT_EDICION_MASTER_KEY`, que llega por env_file del compose).
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 server_live
//! ```
//!
//! * `--test-threads=1`: los tests comparten el fixture (ventanas 530/521).
//! * Sin `BOT_EDICION_MASTER_KEY` o sin el perfil `local` enrolado, los
//!   tests se SALTAN con el motivo impreso.
//! * El CWD de `cargo test` es el crate: el data dir del proyecto se
//!   resuelve desde `CARGO_MANIFEST_DIR`.
//! * `connect_count` (contador D8 del ProfileManager) es la prueba de
//!   conexión COMPARTIDA: dos clientes MCP concurrentes deben ver 1.
//! * 0.3.0: `connection_status` YA NO conecta (peek perezoso) — los tests
//!   que quieren ver `Connected` llaman PRIMERO `server_connect` al
//!   host:port del perfil `local` (leído del `profiles.toml` del data dir).
#![cfg(feature = "live")]

use std::sync::Arc;

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use serde_json::Value;

use bot_edicion::server::{BotServer, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";

/// Data dir del proyecto (`./.data/bot-edicion`), independiente del CWD.
fn data_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.data/bot-edicion")
}

/// `true` si la variable existe y no es vacía.
fn hay_env(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

/// Requisitos del entorno live; `None` = saltar con motivo.
fn requisitos() -> Option<()> {
    if !hay_env(MASTER_KEY_ENV) {
        println!(
            "SKIP: {MASTER_KEY_ENV} no está definida (llega por env_file del compose); \
             sin ella no se puede descifrar la identidad del perfil local"
        );
        return None;
    }
    if !data_dir()
        .join("profiles")
        .join("local")
        .join("identity.age")
        .exists()
    {
        println!(
            "SKIP: el perfil 'local' no está enrolado en {} (bot-edicion enroll); \
             los tests live lo necesitan",
            data_dir().display()
        );
        return None;
    }
    Some(())
}

/// Manager + prototipos de servidor sobre el data dir real del proyecto
/// (un prototipo por sesión MCP: comparten manager y conexión, D8).
fn servidores() -> (Arc<ProfileManager>, BotServer, BotServer) {
    let manager = Arc::new(ProfileManager::open(&data_dir()).expect("abrir profiles.toml"));
    let sesion_1 = BotServer::new("local".to_owned(), Arc::clone(&manager));
    let sesion_2 = BotServer::new("local".to_owned(), Arc::clone(&manager));
    (manager, sesion_1, sesion_2)
}

/// (host, port) del fixture, leídos del `profiles.toml` del data dir live
/// (la misma fuente que usa `serve`; sin números mágicos en el test).
fn host_port_del_fixture() -> (String, u16) {
    let cargados = bot_edicion::data::load_profiles(&data_dir()).expect("leer profiles.toml");
    let perfil = cargados
        .profiles
        .get("local")
        .unwrap_or_else(|| panic!("el perfil 'local' debe existir en profiles.toml"));
    (perfil.host.clone(), perfil.port)
}

/// Contenido de texto de un resultado de tool (la copia en texto de la
/// salida estructurada `Json<T>`).
fn texto_de(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .first()
        .and_then(|block| block.as_text())
        .map(|text| text.text.as_str().to_owned())
        .unwrap_or_default()
}

/// JSON de la salida estructurada (o del texto, como respaldo).
fn json_de(result: &rmcp::model::CallToolResult) -> Value {
    result
        .structured_content
        .clone()
        .unwrap_or_else(|| serde_json::from_str(&texto_de(result)).unwrap_or(Value::Null))
}

/// Llama una tool y devuelve (json, texto crudo); falla el test si la tool
/// devuelve `is_error`.
async fn llamar(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Option<Value>,
) -> (Value, String) {
    let params = match args {
        Some(Value::Object(map)) => CallToolRequestParams::new(name.to_owned()).with_arguments(map),
        _ => CallToolRequestParams::new(name.to_owned()),
    };
    let result = client
        .call_tool(params)
        .await
        .unwrap_or_else(|error| panic!("{name} falló en el transporte: {error}"));
    let raw = texto_de(&result);
    assert!(!result.is_error.unwrap_or(false), "{name}: {raw}");
    (json_de(&result), raw)
}

/// Arranca el lado servidor de un duplex y devuelve el cliente MCP listo
/// (initialize hecho).
async fn cliente_para(server: BotServer) -> rmcp::service::RunningService<rmcp::RoleClient, ()> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let service = server
            .serve(server_transport)
            .await
            .expect("serve sobre duplex");
        let _ = service.waiting().await;
    });
    ().serve(client_transport).await.expect("cliente MCP")
}

/// `server_connect` al fixture (camino REUTILIZAR del perfil local) +
/// `connection_status` después: Connected, modo Teaspeak, grupos del editor
/// con el 9 y UNA sola conexión (D8). 0.3.0: `connection_status` YA NO
/// conecta — la conexión la trae `server_connect`; el peek luego NO
/// reconecta (`connect_count` sigue en 1).
#[tokio::test]
async fn server_live_connection_status_del_perfil_local() {
    if requisitos().is_none() {
        return;
    }
    let (_manager, sesion_1, _sesion_2) = servidores();
    let client = cliente_para(sesion_1).await;
    let (host, port) = host_port_del_fixture();

    // ---- server_connect (REUSE del perfil local): la conexión REAL ----
    let (connect, raw_connect) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    println!("server_connect (live):\n{raw_connect}");
    assert_eq!(
        connect["connected"], true,
        "server_connect debe conectar: {raw_connect}"
    );
    assert_eq!(
        connect["profile"], "local",
        "perfil del fixture: {raw_connect}"
    );

    // ---- connection_status: peek sobre la conexión ya viva ----
    let (value, raw) = llamar(&client, "connection_status", None).await;
    println!("connection_status (live):\n{raw}");
    assert_eq!(value["profile"], "local", "salida: {raw}");
    assert_eq!(value["state"], "Connected", "salida: {raw}");
    assert_eq!(value["mode_used"], "Teaspeak", "salida: {raw}");
    assert_eq!(
        value["connect_count"], 1,
        "el peek NO reconecta: una sola conexión (D8): {raw}"
    );
    let groups = value["editor_groups"].as_array().expect("editor_groups");
    assert!(
        groups.contains(&Value::from(9)),
        "el editor debe estar en el grupo 9 (Server Admin): {raw}"
    );
    assert!(
        value["protected_server_groups"]
            .as_array()
            .expect("protected_server_groups")
            .contains(&Value::from(9)),
        "G2 debe proteger el 9: {raw}"
    );
    assert_eq!(
        value["test_mode"], false,
        "el perfil local sin BOT_EDICION_TEST_MODE no está en modo test: {raw}"
    );
    assert!(
        value["server_version"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "versión del servidor: {raw}"
    );
    assert!(
        value["session_id"].as_str().is_some_and(|v| !v.is_empty()),
        "session_id presente: {raw}"
    );

    client.cancel().await.expect("cancelar cliente");
}

/// DOS sesiones MCP concurrentes comparten la MISMA conexión EDITOR (D8:
/// connect_count sigue en 1) y NO comparten session_id (la auditoría se
/// liga a la sesión MCP). 0.3.0: la conexión la arma `server_connect`
/// (primero, en la sesión 1); las dos `connection_status` concurrentes son
/// peek sobre ESA MISMA conexión — jamás fuerza otra.
#[tokio::test]
async fn server_live_dos_sesiones_comparten_conexion() {
    if requisitos().is_none() {
        return;
    }
    let (manager, sesion_1, sesion_2) = servidores();
    let client1 = cliente_para(sesion_1).await;
    let client2 = cliente_para(sesion_2).await;
    let (host, port) = host_port_del_fixture();

    // ---- server_connect (sesión 1): la ÚNICA conexión real ----
    let (connect, raw_connect) = llamar(
        &client1,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    println!("server_connect sesión 1 (live):\n{raw_connect}");
    assert_eq!(
        connect["connected"], true,
        "precondición: conectar el fixture: {raw_connect}"
    );
    assert_eq!(
        manager.connect_count(),
        1,
        "una sola conexión real (D8): {raw_connect}"
    );

    // Llamadas CONCURRENTES: ambas son peek sobre la MISMA celda (D8):
    // ninguna reconecta, el contador sigue en 1.
    let (result1, result2) = tokio::join!(
        client1.call_tool(CallToolRequestParams::new("connection_status")),
        client2.call_tool(CallToolRequestParams::new("connection_status")),
    );
    let result1 = result1.expect("connection_status sesión 1");
    let result2 = result2.expect("connection_status sesión 2");
    let raw1 = texto_de(&result1);
    let raw2 = texto_de(&result2);
    println!("connection_status sesión 1 (live):\n{raw1}");
    println!("connection_status sesión 2 (live):\n{raw2}");
    assert!(result1.is_error != Some(true), "sesión 1: {raw1}");
    assert!(result2.is_error != Some(true), "sesión 2: {raw2}");

    let value1 = json_de(&result1);
    let value2 = json_de(&result2);

    // D8: la MISMA conexión (contador sin subir pese a las dos sesiones).
    assert_eq!(
        value1["connect_count"], 1,
        "sesión 1 debe ver 1 conexión: {raw1}"
    );
    assert_eq!(
        value2["connect_count"], 1,
        "sesión 2 debe ver 1 conexión: {raw2}"
    );

    // Sesiones distintas: los tokens de confirmación no se cruzan (3.5).
    let session1 = value1["session_id"].as_str().expect("session_id 1");
    let session2 = value2["session_id"].as_str().expect("session_id 2");
    assert_ne!(
        session1, session2,
        "dos sesiones MCP nunca comparten session_id: {raw1}\n{raw2}"
    );

    // Ambas ven el mismo servidor y editor.
    assert_eq!(value1["state"], "Connected");
    assert_eq!(value2["state"], "Connected");

    client1.cancel().await.expect("cancelar cliente 1");
    client2.cancel().await.expect("cancelar cliente 2");
}
