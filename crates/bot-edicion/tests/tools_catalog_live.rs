//! Tests EN VIVO de las tools de CATÁLOGO + recursos MCP (tarea 5.4) contra
//! el fixture TeaSpeak local (`teaspeak:9987`) con el perfil `local` YA
//! ENROLADO en `./.data/bot-edicion/` del proyecto. Arnés copiado de
//! `tools_read_live.rs` (tarea 5.2): cliente MCP in-process sobre duplex.
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 tools_catalog_live
//! ```
//!
//! * UNA sola conexión para TODA la batería (plan §6) y UN solo test
//!   combinado: las tools de catálogo son SÓLO LECTURA (no mutan nada del
//!   fixture).
//! * Sin `BOT_EDICION_MASTER_KEY` o sin el perfil `local` enrolado, el test
//!   se SALTAN con el motivo impreso.
#![cfg(feature = "live")]

use std::sync::Arc;

use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, ReadResourceRequestParams};
use serde_json::Value;

use bot_edicion::server::{BotServer, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Nickname D9 del EDITOR con el prefijo por defecto del fixture local.
const EDITOR_NICKNAME: &str = "Bot Edicion (EDITOR)";
/// URI del recurso del perfil activo del fixture.
const PROFILE_RESOURCE_URI: &str = "botedicion://profiles/local/permissions";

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

/// Llama una tool; falla el test si devuelve `is_error`. Devuelve (json, raw).
async fn llamar(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    name: &str,
    args: Option<Value>,
) -> (Value, String) {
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
    assert!(
        result.is_error != Some(true),
        "{name} devolvió error: {raw}"
    );
    (json_de(&result), raw)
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

/// `perm_explain` con el cliente referido por NICKNAME, tolerante al QUIRK
/// TeaSpeak del fixture (documentado en `tools_read_live.rs`): cuando la
/// identidad acaba de sostener varias conexiones, `clientdbfind` responde
/// VACÍO y la resolución por nickname falla. Reintento único tras 3 s y, si
/// sigue sin resolver, FALLBACK por cldbid (vía `clientdbinfo`, otro camino
/// del server): el test sigue cubriendo la tool con evidencia real.
///
/// Devuelve (json, raw, resuelto_por_cldbid).
async fn perm_explain_editor_con_reintento(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    editor_cldbid: u64,
    channel: &str,
    permission: &str,
    lang: &str,
) -> (Value, String, bool) {
    let args = serde_json::json!({
        "client": EDITOR_NICKNAME,
        "channel": channel,
        "permission": permission,
        "lang": lang,
    });
    let mut llamada = llamar_blanda(client, "perm_explain", Some(args.clone())).await;
    if llamada.is_error && llamada.raw.contains("not found: client") {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        llamada = llamar_blanda(client, "perm_explain", Some(args)).await;
    }
    if llamada.is_error && llamada.raw.contains("not found: client") {
        println!(
            "QUIRK TeaSpeak: clientdbfind no resuelve el nickname ahora (antiflood/\
             búsqueda vacía tras varias conexiones); fallback por cldbid={editor_cldbid}"
        );
        let fallback = llamar_blanda(
            client,
            "perm_explain",
            Some(serde_json::json!({
                "client": editor_cldbid.to_string(),
                "channel": channel,
                "permission": permission,
                "lang": lang,
            })),
        )
        .await;
        assert!(
            !fallback.is_error,
            "perm_explain por nickname Y por cldbid={editor_cldbid} falló: {}",
            fallback.raw
        );
        return (fallback.value, fallback.raw, true);
    }
    assert!(
        !llamada.is_error,
        "perm_explain devolvió error: {}",
        llamada.raw
    );
    (llamada.value, llamada.raw, false)
}

/// La batería COMPLETA de catálogo sobre UNA conexión EDITOR:
/// permissions_search (EN y ES), permission_get, permissions_categories,
/// perm_explain y los dos recursos MCP (`resources/list` + `resources/read`),
/// en orden y con aserciones sobre la salida estructurada.
#[tokio::test]
async fn tools_catalog_live_busqueda_get_categorias_explain_recursos() {
    if requisitos().is_none() {
        return;
    }
    let client = cliente_para(servidor()).await;

    // ---- permissions_search {text: "talk power"} (EN) ----
    let (value, raw) = llamar(
        &client,
        "permissions_search",
        Some(serde_json::json!({ "text": "talk power" })),
    )
    .await;
    println!("permissions_search 'talk power' (live):\n{raw}");
    assert!(
        value["total"].as_u64().is_some_and(|t| t >= 1),
        "salida: {raw}"
    );
    assert!(value["page"] == 0, "primera página: {raw}");
    assert!(value["page_size"] == 50, "page_size por defecto: {raw}");
    let items = value["items"].as_array().expect("items");
    let talk = items
        .iter()
        .find(|p| p["name"] == "i_client_talk_power")
        .expect("i_client_talk_power entre los resultados");
    println!(
        "QUOTE permissions_search item: {}",
        serde_json::to_string(talk).expect("serializar")
    );
    assert_eq!(talk["kind"], "int", "i_* es entero: {talk}");
    assert_eq!(
        talk["present_on_server"], true,
        "el fixture lo tiene: {talk}"
    );
    assert!(
        talk["category_label_en"]
            .as_str()
            .is_some_and(|l| !l.is_empty())
            && talk["category_label_es"]
                .as_str()
                .is_some_and(|l| !l.is_empty()),
        "etiquetas de categoría bilingües: {talk}"
    );

    // ---- permissions_search {text: "crear canal", lang: "es"} ----
    let (value, raw) = llamar(
        &client,
        "permissions_search",
        Some(serde_json::json!({ "text": "crear canal", "lang": "es" })),
    )
    .await;
    println!("permissions_search 'crear canal' lang=es (live):\n{raw}");
    assert!(
        value["total"].as_u64().is_some_and(|t| t >= 1),
        "las desc ES de creación de canales deben matchear: {raw}"
    );
    let items = value["items"].as_array().expect("items");
    let creation = items
        .iter()
        .find(|p| p["name"] == "b_channel_create_temporary")
        .expect("b_channel_create_temporary entre los resultados");
    println!(
        "QUOTE permissions_search item (ES): {}",
        serde_json::to_string(creation).expect("serializar")
    );
    assert!(
        creation["desc_es"]
            .as_str()
            .is_some_and(|d| d.contains("Crear canales temporales")),
        "desc ES del catálogo: {creation}"
    );

    // ---- permission_get {name: "b_channel_create_temporary"} ----
    let (value, raw) = llamar(
        &client,
        "permission_get",
        Some(serde_json::json!({ "name": "b_channel_create_temporary" })),
    )
    .await;
    println!("permission_get b_channel_create_temporary (live):\n{raw}");
    assert_eq!(value["name"], "b_channel_create_temporary", "salida: {raw}");
    assert_eq!(value["kind"], "bool", "b_* es bool: {raw}");
    assert_eq!(
        value["present_on_server"], true,
        "el fixture lo tiene: {raw}"
    );
    assert!(
        value["desc_es"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "desc_es no vacía: {raw}"
    );
    println!(
        "QUOTE permission_get desc_es: {}",
        value["desc_es"].as_str().expect("desc_es")
    );
    assert!(
        value["value_semantics"]
            .as_str()
            .is_some_and(|s| s.contains("0") && s.contains("1")),
        "semántica bool: {raw}"
    );
    assert!(
        value["glossary"]
            .as_str()
            .is_some_and(|g| !g.trim().is_empty()),
        "glosario: {raw}"
    );

    // ---- permissions_categories ----
    let (value, raw) = llamar(&client, "permissions_categories", None).await;
    println!("permissions_categories (live):\n{raw}");
    let count = value["count"].as_u64().expect("count");
    assert!(
        (20..=30).contains(&count),
        "25-ish categorías, salió {count}: {raw}"
    );
    println!("QUOTE permissions_categories count: {count}");
    let categories = value["categories"].as_array().expect("categories");
    assert_eq!(
        categories.len() as u64,
        count,
        "count == len(categories): {raw}"
    );
    let total_counts: u64 = categories
        .iter()
        .map(|c| c["count"].as_u64().expect("count por categoría"))
        .sum();
    assert!(
        total_counts >= 359,
        "los conteos reflejan el permissionlist EN VIVO del fixture (suma={total_counts}): {raw}"
    );
    let creation_cat = categories
        .iter()
        .find(|c| c["id_end"] == 111)
        .expect("categoría 111");
    assert_eq!(creation_cat["label_en"], "Channel creation", "{raw}");
    assert_eq!(creation_cat["label_es"], "Creación de canales", "{raw}");

    // ---- perm_explain (EDITOR × canal por defecto × creación temporal) ----
    // cldbid del EDITOR para el fallback del QUIRK (ver el helper).
    let (status, _) = llamar(&client, "connection_status", None).await;
    let editor_cldbid = status["editor_cldbid"].as_u64().expect("editor_cldbid");
    // Ruta del canal por defecto (igual que tools_read_live).
    let (list, raw) = llamar(&client, "channel_list", None).await;
    println!("channel_list (live, para la ruta del default):\n{raw}");
    let default_path = list["channels"]
        .as_array()
        .expect("channels")
        .iter()
        .find(|c| c["default_channel"] == true)
        .expect("canal por defecto")["path"]
        .as_str()
        .expect("path")
        .to_owned();
    let (value, raw, por_cldbid) = perm_explain_editor_con_reintento(
        &client,
        editor_cldbid,
        &default_path,
        "b_channel_create_temporary",
        "en",
    )
    .await;
    if por_cldbid {
        println!(
            "perm_explain resuelto por cldbid={editor_cldbid} (fallback del QUIRK); \
             la petición del brief era por nickname '{EDITOR_NICKNAME}'"
        );
    }
    println!("perm_explain {EDITOR_NICKNAME} × '{default_path}' (live):\n{raw}");
    assert_eq!(
        value["permission"], "b_channel_create_temporary",
        "salida: {raw}"
    );
    assert_eq!(
        value["verdict"]["status"], "granted",
        "el EDITOR lleva Server Admin ⇒ concedido: {raw}"
    );
    println!(
        "QUOTE perm_explain verdict: {}",
        serde_json::to_string(&value["verdict"]).expect("serializar")
    );
    assert_eq!(value["verdict"]["value"], 1, "bool true = 1: {raw}");
    let layers = value["layers"].as_array().expect("layers");
    let sa_layer = layers
        .iter()
        .find(|l| {
            l["layer"] == 1
                && l["source"]
                    .as_str()
                    .is_some_and(|s| s.contains("Server Admin"))
        })
        .expect("capa del grupo Server Admin");
    println!(
        "QUOTE perm_explain layer: {}",
        serde_json::to_string(sa_layer).expect("serializar")
    );
    assert_eq!(sa_layer["value"], 1, "valor de la capa: {sa_layer}");
    assert_eq!(sa_layer["is_grant"], false, "fila apply: {sa_layer}");
    let rendered = value["rendered"].as_str().expect("rendered");
    assert!(
        rendered.contains("GRANTED") && rendered.contains("Verdict"),
        "rendered EN: {rendered}"
    );

    // ---- recursos MCP: resources/list + resources/read ----
    let listed = client
        .list_resources(None)
        .await
        .expect("resources/list sobre el cliente in-process");
    let uris: Vec<&str> = listed.resources.iter().map(|r| r.uri.as_str()).collect();
    println!("resources/list (live): {uris:?}");
    assert!(
        uris.contains(&"botedicion://catalog/permissions"),
        "recurso estático listado: {uris:?}"
    );
    assert!(
        uris.contains(&PROFILE_RESOURCE_URI),
        "recurso del perfil ACTIVO listado con su nombre en la URI: {uris:?}"
    );

    let catalog_read = client
        .read_resource(ReadResourceRequestParams::new(
            "botedicion://catalog/permissions",
        ))
        .await
        .expect("resources/read del catálogo");
    let catalog_text = catalog_read
        .contents
        .first()
        .map(|contents| match contents {
            rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
            other => panic!("el recurso del catálogo es texto: {other:?}"),
        })
        .expect("contents no vacío");
    let first_line = catalog_text
        .lines()
        .next()
        .expect("primera línea")
        .to_owned();
    println!("QUOTE resources/read botedicion://catalog/permissions first line: {first_line}");
    let doc: Value = serde_json::from_str(&catalog_text).expect("JSON válido");
    assert_eq!(doc["schema_version"], 1, "schema_version: {first_line}");
    assert!(
        doc["total_permissions"].as_u64().is_some_and(|t| t >= 359),
        "total del catálogo embebido: {first_line}"
    );
    assert!(
        doc["categories"]
            .as_array()
            .is_some_and(|c| (20..=30).contains(&c.len())),
        "categorías con etiquetas: {first_line}"
    );

    // El recurso del perfil (vista MERGED con el permissionlist EN VIVO).
    let profile_read = client
        .read_resource(ReadResourceRequestParams::new(PROFILE_RESOURCE_URI))
        .await
        .expect("resources/read del perfil");
    let profile_text = profile_read
        .contents
        .first()
        .map(|contents| match contents {
            rmcp::model::ResourceContents::TextResourceContents { text, .. } => text.clone(),
            other => panic!("el recurso del perfil es texto: {other:?}"),
        })
        .expect("contents no vacío");
    let doc: Value = serde_json::from_str(&profile_text).expect("JSON válido");
    println!(
        "QUOTE resources/read {PROFILE_RESOURCE_URI}: profile={} total={} uncatalogued={} listed={}",
        doc["profile"], doc["total"], doc["uncatalogued"], doc["listed"]
    );
    assert_eq!(doc["profile"], "local", "perfil activo: {profile_text}");
    assert!(
        doc["total"].as_u64().is_some_and(|t| t >= 359),
        "vista merged ≥ catálogo embebido: {profile_text}"
    );
    assert!(
        doc["listed"].as_u64().is_some_and(|l| l <= 200),
        "recursos MCP pequeños (máx 200 nombres): {profile_text}"
    );
    assert!(
        doc["note"]
            .as_str()
            .is_some_and(|n| n.contains("permissions_search")),
        "nota hacia permissions_search: {profile_text}"
    );

    // URI desconocida → error de recurso no encontrado (no pánico).
    let missing = client
        .read_resource(ReadResourceRequestParams::new("botedicion://nope"))
        .await;
    assert!(missing.is_err(), "URI desconocida debe fallar: {missing:?}");

    client.cancel().await.expect("cancelar cliente");
}
