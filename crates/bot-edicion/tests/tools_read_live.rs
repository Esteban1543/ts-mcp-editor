//! Tests EN VIVO de las tools de LECTURA (tarea 5.2) contra el fixture
//! TeaSpeak local (`teaspeak:9987`) con el perfil `local` YA ENROLADO en
//! `./.data/bot-edicion/` del proyecto. Arnés copiado de `server_live.rs`
//! (tarea 5.1): cliente MCP in-process sobre duplex.
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 tools_read_live
//! ```
//!
//! * UNA sola conexión para TODA la batería (plan §6): reconectar la misma
//!   identidad N veces seguidas estresa el antiflood/ventanas del fixture y
//!   produce respuestas ruidosas (clientdbfind vacío, 4864 esporádico).
//! * Las tools probadas son SÓLO LECTURA: no mutan nada del fixture.
//! * Sin `BOT_EDICION_MASTER_KEY` o sin el perfil `local` enrolado, el test
//!   se SALTAN con el motivo impreso.
//! * 0.3.0: `profile_list` (como `connection_status`) YA NO conecta (peek):
//!   la batería abre con `server_connect` al host:port del perfil `local`.
#![cfg(feature = "live")]

use std::sync::Arc;

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use serde_json::Value;

use bot_edicion::server::{BotServer, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Nickname D9 del EDITOR con el prefijo por defecto del fixture local.
const EDITOR_NICKNAME: &str = "Bot Edicion (EDITOR)";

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

/// Manager + servidor sobre el data dir real del proyecto.
fn servidor() -> BotServer {
    let manager = Arc::new(ProfileManager::open(&data_dir()).expect("abrir profiles.toml"));
    BotServer::new("local".to_owned(), manager)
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

/// Resultado blando de una llamada (sin aserciones; para reintentos).
struct Llamada {
    value: Value,
    raw: String,
    is_error: bool,
}

/// Ejecuta una tool sin aserciones (para los reintentos tolerantes).
async fn llamar_blanda(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Option<Value>,
) -> Llamada {
    let params = match args {
        Some(Value::Object(map)) => CallToolRequestParams::new(name.to_owned()).with_arguments(map),
        Some(other) => panic!("los argumentos de {name} deben ser un objeto JSON: {other}"),
        None => CallToolRequestParams::new(name.to_owned()),
    };
    let result = client
        .call_tool(params)
        .await
        .unwrap_or_else(|error| panic!("{name} falló en el transporte: {error}"));
    let raw = texto_de(&result);
    Llamada {
        is_error: result.is_error == Some(true),
        value: json_de(&result),
        raw,
    }
}

/// Llama una tool y devuelve (json, texto crudo); falla el test si la tool
/// devuelve `is_error`.
async fn llamar(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Option<Value>,
) -> (Value, String) {
    let llamada = llamar_blanda(client, name, args).await;
    assert!(!llamada.is_error, "{name} devolvió error: {}", llamada.raw);
    (llamada.value, llamada.raw)
}

/// `client_find` con tolerancia al antiflood del fixture: cuando la
/// identidad acaba de sostener varias conexiones seguidas, `clientdbfind`
/// (búsqueda por nickname) puede responder VACÍO. Reintento único tras 3 s
/// y, si sigue sin resolver, FALLBACK por cldbid (vía `clientdbinfo`, otro
/// camino del server): el test sigue cubriendo la tool con evidencia real.
///
/// Devuelve (json, raw, resuelto_por_cldbid).
async fn client_find_editor_con_reintento(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    editor_cldbid: u64,
) -> (Value, String, bool) {
    let por_nickname = serde_json::json!({ "query": EDITOR_NICKNAME });
    let mut llamada = llamar_blanda(client, "client_find", Some(por_nickname.clone())).await;
    if llamada.is_error && llamada.raw.contains("not found: client") {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        llamada = llamar_blanda(client, "client_find", Some(por_nickname)).await;
    }
    if llamada.is_error && llamada.raw.contains("not found: client") {
        println!(
            "QUIRK TeaSpeak: clientdbfind no resuelve el nickname ahora (antiflood/\
             búsqueda vacía tras varias conexiones); fallback por cldbid={editor_cldbid}"
        );
        let fallback = llamar_blanda(
            client,
            "client_find",
            Some(serde_json::json!({ "query": editor_cldbid.to_string() })),
        )
        .await;
        assert!(
            !fallback.is_error,
            "client_find por nickname Y por cldbid={editor_cldbid} falló: {}",
            fallback.raw
        );
        return (fallback.value, fallback.raw, true);
    }
    assert!(
        !llamada.is_error,
        "client_find devolvió error: {}",
        llamada.raw
    );
    (llamada.value, llamada.raw, false)
}

/// sgid del grupo "Server Admin" NORMAL (type 1) desde group_list (el
/// nombre está duplicado con la plantilla type 0: se desambigua por type).
async fn server_admin_normal_id(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
) -> (u64, Value, String) {
    let (value, raw) = llamar(
        client,
        "group_list",
        Some(serde_json::json!({ "kind": "server" })),
    )
    .await;
    let groups = value["groups"].as_array().expect("groups");
    let sa = groups
        .iter()
        .find(|g| g["name"] == "Server Admin" && g["type"] == 1)
        .expect("Server Admin normal (type 1)");
    let id = sa["id"].as_u64().expect("sgid");
    (id, value, raw)
}

/// La batería COMPLETA de lectura sobre UNA conexión EDITOR: profile_list,
/// server_info, channel_list, channel_get, group_list, group_members,
/// client_find y perm_list, en orden y con aserciones sobre la salida
/// estructurada (Json<T>).
///
/// QUIRK TeaSpeak 1.5.6 (hallazgo de 5.2, reportado al orquestador):
/// `servergroupclientlist` vuelve VACÍO para membresías escritas vía
/// `privilegekeyuse` (el EDITOR lleva el sgid "Server Admin" normal en la
/// vista viva —client_find/clientlist— pero el listado persistente no lo
/// muestra; mismo patrón que el HALLAZGO LIVE de `channelgroupclientlist`
/// documentado en `bed-core/src/live.rs`). La corrección de datos vive en
/// `bed-core::live::LiveServerApi::group_members` (fuera del alcance 5.2).
#[tokio::test]
async fn tools_read_live_todas_las_tools_de_lectura() {
    if requisitos().is_none() {
        return;
    }
    let client = cliente_para(servidor()).await;
    let (host, port) = host_port_del_fixture();

    // ---- server_connect (0.3.0: profile_list es peek y no conecta) ----
    let (connect, raw_connect) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    assert_eq!(
        connect["connected"], true,
        "precondición: la ÚNICA conexión de la batería: {raw_connect}"
    );

    // ---- profile_list ----
    let (value, raw) = llamar(&client, "profile_list", None).await;
    println!("profile_list (live):\n{raw}");
    assert!(
        value["count"].as_u64().is_some_and(|c| c >= 1),
        "salida: {raw}"
    );
    let profiles = value["profiles"].as_array().expect("profiles");
    let local = profiles
        .iter()
        .find(|p| p["name"] == "local")
        .expect("perfil local");
    assert_eq!(local["active"], true, "el local es el servido: {raw}");
    assert_eq!(local["connected"], true, "conectado: {raw}");
    assert!(
        local["address"]
            .as_str()
            .is_some_and(|a| a.contains("9987")),
        "host:port: {raw}"
    );
    assert_eq!(
        local["test_mode"], false,
        "sin BOT_EDICION_TEST_MODE: {raw}"
    );
    assert!(
        local["protected_server_groups_count"]
            .as_u64()
            .is_some_and(|c| c >= 1),
        "G2 cuenta el 9: {raw}"
    );

    // ---- server_info ----
    let (value, raw) = llamar(&client, "server_info", None).await;
    println!("server_info (live):\n{raw}");
    assert!(
        value["version"].as_str().is_some_and(|v| !v.is_empty()),
        "versión: {raw}"
    );
    assert!(
        value["platform"].as_str().is_some_and(|v| !v.is_empty()),
        "plataforma: {raw}"
    );
    assert!(
        value["name"].as_str().is_some_and(|v| !v.is_empty()),
        "nombre del server: {raw}"
    );
    assert!(value["welcome"].is_string(), "welcome: {raw}");
    assert!(
        value["clients_online"].as_i64().is_some_and(|c| c >= 1),
        "el EDITOR está conectado: {raw}"
    );
    assert!(
        value["properties"]["virtualserver_name"].is_string(),
        "propiedades legibles: {raw}"
    );

    // ---- channel_list (QUOTE del canal por defecto) ----
    let (list, raw) = llamar(&client, "channel_list", None).await;
    println!("channel_list (live):\n{raw}");
    let channels = list["channels"].as_array().expect("channels");
    assert!(
        list["count"].as_u64().is_some_and(|c| c >= 1),
        "salida: {raw}"
    );
    let paths: Vec<&str> = channels.iter().filter_map(|c| c["path"].as_str()).collect();
    let mut sorted = paths.clone();
    sorted.sort_unstable();
    assert_eq!(paths, sorted, "ordenado por path: {paths:?}");
    let default = channels
        .iter()
        .find(|c| c["default_channel"] == true)
        .expect("canal por defecto");
    println!(
        "QUOTE channel_list default-channel line: {}",
        serde_json::to_string(default).expect("serializar")
    );
    assert!(
        default["path"].as_str().is_some_and(|p| !p.is_empty()),
        "ruta del default: {raw}"
    );
    assert_eq!(default["depth"], 1, "el default está en la raíz: {raw}");

    // ---- connection_status (contexto del EDITOR para los pasos siguientes) ----
    let (status, _) = llamar(&client, "connection_status", None).await;
    let editor_cldbid = status["editor_cldbid"].as_u64().expect("editor_cldbid");
    let editor_groups_status = status["editor_groups"].clone();

    // ---- channel_get (por RUTA del canal por defecto) ----
    let default_path = default["path"].as_str().expect("path").to_owned();
    let (value, raw) = llamar(
        &client,
        "channel_get",
        Some(serde_json::json!({ "channel": default_path })),
    )
    .await;
    println!("channel_get '{default_path}' (live):\n{raw}");
    assert_eq!(
        value["channel"]["path"],
        default_path.as_str(),
        "salida: {raw}"
    );
    assert!(value["channel"]["cid"].as_u64().is_some(), "cid: {raw}");
    assert!(value["perms"].is_array(), "perms nivel 3: {raw}");
    assert!(
        value["summary"].as_str().is_some_and(|s| !s.is_empty()),
        "summary: {raw}"
    );

    // ---- client_find (nickname EXACTO del EDITOR): membresía REAL ----
    // Con reintento y fallback por cldbid (ver el helper): `clientdbfind`
    // a veces responde VACÍO cuando la identidad acaba de sostener varias
    // conexiones (antiflood/rate silencioso del fixture).
    let (value, raw, por_cldbid) = client_find_editor_con_reintento(&client, editor_cldbid).await;
    if por_cldbid {
        println!("client_find resuelto por cldbid={editor_cldbid} (fallback del QUIRK)");
    }
    println!("client_find (live):\n{raw}");
    assert_eq!(value["connected"], true, "el EDITOR está conectado: {raw}");
    assert_eq!(value["cldbid"], editor_cldbid, "cldbid: {raw}");
    assert!(value["clid"].as_u64().is_some(), "clid vivo: {raw}");
    if !por_cldbid {
        assert_eq!(value["nickname"], EDITOR_NICKNAME, "nickname: {raw}");
    }
    let editor_groups = value["groups"].as_array().expect("groups").clone();
    // La vista viva (Book) y connection_status coinciden en los grupos.
    assert_eq!(
        Value::from(editor_groups.as_slice()),
        editor_groups_status,
        "grupos del editor: {editor_groups:?} vs {editor_groups_status}"
    );

    // ---- group_list (server): el Server Admin normal existe, con counts ----
    let (sa_id, value, raw) = server_admin_normal_id(&client).await;
    println!("group_list server (live):\n{raw}");
    assert_eq!(value["kind"], "server", "salida: {raw}");
    let groups = value["groups"].as_array().expect("groups");
    assert!(
        groups.iter().any(|g| g["name"] == "Server Admin"),
        "Server Admin presente: {raw}"
    );
    // Grupo query (Guest Server Query en el fixture): sin conteo.
    if let Some(query) = groups.iter().find(|g| g["type_name"] == "query") {
        assert!(
            query["member_count"].is_null(),
            "plantilla/query sin conteo: {query}"
        );
    }
    // El EDITOR lleva el "Server Admin" normal (vista viva del Book, vía
    // client_find): la prueba fuerte de la membresía.
    assert!(
        editor_groups.iter().any(|g| g == sa_id),
        "el EDITOR lleva el Server Admin normal (sgid={sa_id}): {editor_groups:?}"
    );

    // ---- group_members (Server Admin normal): forma del contrato ----
    let (value, raw) = llamar(
        &client,
        "group_members",
        Some(serde_json::json!({ "kind": "server", "group": sa_id.to_string() })),
    )
    .await;
    println!("group_members sgid={sa_id} (live):\n{raw}");
    assert_eq!(value["group_id"], sa_id, "salida: {raw}");
    assert_eq!(value["group_name"], "Server Admin", "nombre: {raw}");
    assert_eq!(value["kind"], "server", "kind: {raw}");
    let members = value["members"].as_array().expect("members");
    assert_eq!(
        value["count"].as_u64(),
        Some(members.len() as u64),
        "count == len(members): {raw}"
    );
    if members.iter().any(|m| m["cldbid"] == editor_cldbid) {
        println!("el EDITOR (cldbid={editor_cldbid}) aparece en el listado persistente");
    } else {
        println!(
            "QUIRK TeaSpeak: servergroupclientlist no lista la membresía escrita por \
             privilegekeyuse (editor cldbid={editor_cldbid}); la membresía real se \
             verificó arriba vía client_find"
        );
    }

    // ---- perm_list (Server Admin normal): QUOTE de una entrada ----
    let (value, raw) = llamar(
        &client,
        "perm_list",
        Some(serde_json::json!({ "target_type": "server_group", "group": sa_id.to_string() })),
    )
    .await;
    println!("perm_list sgid={sa_id} (live):\n{raw}");
    assert_eq!(value["target_kind"], "server_group", "salida: {raw}");
    assert_eq!(
        value["target_id"],
        format!("sgid={sa_id}"),
        "id resuelto: {raw}"
    );
    let perms = value["perms"].as_array().expect("perms");
    assert!(
        perms.iter().any(|p| p["name"] == "i_group_modify_power"
            || p["name"] == "i_permission_modify_power"
            || p["name"] == "b_permission_modify_power_ignore"),
        "Server Admin con poder de modificar grupos/permisos: {raw}"
    );
    if let Some(entry) = perms.first() {
        println!(
            "QUOTE perm_list entry: {}",
            serde_json::to_string(entry).expect("serializar")
        );
    }

    client.cancel().await.expect("cancelar cliente");
}
