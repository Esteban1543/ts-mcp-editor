//! Tests EN VIVO de las tools de cambios (tarea 5.3) contra el fixture
//! TeaSpeak local (`teaspeak:9987`), perfil `local` YA ENROLADO en
//! `./.data/bot-edicion/` (harness de `server_live.rs`, tarea 5.1).
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 \
//!     tools_changes_live
//! ```
//!
//! * `--test-threads=1`: el fixture se comparte.
//! * test_mode OFF para `local` (sin `BOT_EDICION_TEST_MODE`): los caminos
//!   DESTRUCTIVOS son ejercitables de verdad.
//! * El fixture es COMPARTIDO con otras sesiones de testing en paralelo:
//!   los nombres son fijos y propietarios (`[mcp-test] ch1/ch2/ch3`,
//!   `[mcp-test] perms`, `[mcp-test] cg`), el barrido inicial/final toca
//!   SÓLO esos nombres.
//!
//! El corazón del test es el modelo de EJECUCIÓN INMEDIATA (sin tokens de
//! confirmación ni `plan_apply`):
//!
//! 1. `dry_run=true` → preview SIN efecto alguno y SIN snapshot escrito;
//! 2. la llamada destructiva normal EJECUTA YA: salida con `executed=true`,
//!    resultado y `auto_snapshot` (`auto-<millis>.json`) escrito ANTES;
//! 3. el efecto real se verifica con tools de LECTURA (before/after);
//! 4. `perm_set` aplica CUALQUIER número de entradas directamente;
//! 5. G2 se superficia EN la llamada: borrar el grupo protegido (o crear
//!    keys hacia él) falla visible y el estado queda intacto;
//! 6. `audit.jsonl` referencia la PROPIA tool (con los secretos redactados).
#![cfg(feature = "live")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bed_core::api::ServerApi as _;
use bed_core::model::{Group, GroupKind, PermTarget};

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use serde_json::{Value, json};

use bot_edicion::server::{BotServer, ConnectedProfile, ProfileManager};
use bot_edicion::tools::changes::token_list_core;

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
const PREFIX: &str = "[mcp-test]";
/// Nombres propietarios del test (el fixture se comparte con otras
/// sesiones: sólo estos se barren al inicio y se exigen al final).
const NOMBRE_CH1: &str = "[mcp-test] ch1";
const NOMBRE_CH2: &str = "[mcp-test] ch2";
const NOMBRE_CH3: &str = "[mcp-test] ch3";
const NOMBRE_GRUPO: &str = "[mcp-test] perms";
const NOMBRE_CG: &str = "[mcp-test] cg";
const DESC_TOKEN: &str = "[mcp-test] key";

/// Data dir del proyecto (`./.data/bot-edicion`), independiente del CWD.
fn data_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.data/bot-edicion")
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

/// Manager + sesión MCP sobre el data dir real del proyecto.
fn servidores() -> (Arc<ProfileManager>, BotServer) {
    let manager = Arc::new(ProfileManager::open(&data_dir()).expect("abrir profiles.toml"));
    let sesion = BotServer::new("local".to_owned(), Arc::clone(&manager));
    (manager, sesion)
}

/// Contenido de texto de un resultado de tool.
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

/// Arranca el lado servidor de un duplex y devuelve el cliente MCP listo.
async fn cliente_para(server: BotServer) -> RunningService<rmcp::RoleClient, ()> {
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    tokio::spawn(async move {
        let service = server.serve(server_transport).await.expect("serve");
        let _ = service.waiting().await;
    });
    ().serve(client_transport).await.expect("cliente MCP")
}

/// Llama una tool por el cliente MCP con argumentos JSON.
async fn llamar(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> rmcp::model::CallToolResult {
    let arguments = serde_json::from_value(args).expect("argumentos como objeto");
    client
        .call_tool(CallToolRequestParams::new(tool.to_owned()).with_arguments(arguments))
        .await
        .expect("tools/call responde")
}

/// Llama una tool y EXIGE que sea un error visible (is_error) con el texto
/// esperado; devuelve el mensaje completo.
async fn llamar_error(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
    esperado: &str,
) -> String {
    let result = llamar(client, tool, args).await;
    let raw = texto_de(&result);
    assert_eq!(result.is_error, Some(true), "'{tool}' debía fallar: {raw}");
    assert!(
        raw.contains(esperado),
        "'{tool}': el mensaje debe mencionar '{esperado}': {raw}"
    );
    raw
}

/// Ejecuta una tool destructiva (modelo nuevo: ejecución INMEDIATA, sin
/// tokens ni `plan_apply`) y exige la forma de salida `DestructiveOutput`:
/// `executed=true`, resultado presente y `auto_snapshot`
/// (`auto-<millis>.json`) escrito ANTES de tocar nada. Devuelve el JSON.
async fn ejecutar_destructiva(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> Value {
    let result = llamar(client, tool, args).await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "'{tool}': {raw}");
    let salida = json_de(&result);
    assert_eq!(salida["executed"], true, "ejecución inmediata: {salida}");
    assert!(
        salida["auto_snapshot"]
            .as_str()
            .is_some_and(|s| s.starts_with("auto-")),
        "pre-snapshot automático presente: {salida}"
    );
    assert!(salida["result"].is_object(), "resultado presente: {salida}");
    assert!(
        salida["note"]
            .as_str()
            .is_some_and(|n| n.contains("EXECUTED")),
        "nota de ejecución: {salida}"
    );
    salida
}

/// dry_run=true: preview SIN efectos y SIN snapshot escrito (`executed=false`).
async fn preview_destructiva(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> Value {
    let mut args = args;
    args["dry_run"] = json!(true);
    let result = llamar(client, tool, args).await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "dry_run de '{tool}': {raw}");
    let salida = json_de(&result);
    assert_eq!(salida["executed"], false, "dry-run: {salida}");
    assert!(salida["result"].is_null(), "sin resultado: {salida}");
    assert!(salida["auto_snapshot"].is_null(), "sin snapshot: {salida}");
    assert!(
        salida["note"]
            .as_str()
            .is_some_and(|n| n.contains("DRY-RUN")),
        "nota de dry-run: {salida}"
    );
    salida
}

/// Espera (poll) a que una condición sobre el estado del servidor se cumpla.
async fn esperar<F, Fut>(que: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..100 {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timeout (5 s) esperando: {que}");
}

/// ¿Existe el canal `cid` en el árbol (vía api)?
async fn canal_existe(state: &Arc<ConnectedProfile>, cid: u32) -> bool {
    state
        .api()
        .channels()
        .await
        .expect("channels")
        .iter()
        .any(|c| c.cid == cid)
}

/// Cid del canal con ese nombre EXACTO (vía api).
async fn cid_por_nombre(state: &Arc<ConnectedProfile>, nombre: &str) -> Option<u32> {
    state
        .api()
        .channels()
        .await
        .expect("channels")
        .into_iter()
        .find(|c| c.name == nombre)
        .map(|c| c.cid)
}

/// Barrido de los restos PROPIOS de ejecuciones previas (idempotente,
/// tolerante a fallos): SÓLO los nombres de este test, nada más — el
/// fixture se comparte con otras sesiones de testing.
async fn pre_limpieza(state: &Arc<ConnectedProfile>) {
    for nombre in [NOMBRE_CH1, NOMBRE_CH2, NOMBRE_CH3] {
        if let Some(cid) = cid_por_nombre(state, nombre).await {
            let _ = state.api().delete_channel(cid, true).await;
        }
    }
    for (kind, nombre) in [
        (GroupKind::Server, NOMBRE_GRUPO),
        (GroupKind::Channel, NOMBRE_CG),
    ] {
        let grupos = match kind {
            GroupKind::Server => state.api().server_groups().await,
            GroupKind::Channel => state.api().channel_groups().await,
        };
        if let Ok(grupos) = grupos
            && let Some(id) = grupos.into_iter().find(|g| g.name == nombre).map(|g| g.id)
        {
            let _ = state.api().delete_group(kind, id, true).await;
        }
    }
    for token in token_list_core(state.api())
        .await
        .map(|t| {
            t.tokens
                .into_iter()
                .filter(|t| t.description == DESC_TOKEN)
                .map(|t| t.token)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
    {
        let _ = state.api().token_delete(&token).await;
    }
    // Welcome con restos de prueba → valor de fábrica del fixture.
    if let Ok(info) = state.api().server_info().await
        && info.welcome.contains(PREFIX)
    {
        let _ = state
            .api()
            .server_edit(&BTreeMap::from([(
                "virtualserver_welcomemessage".to_owned(),
                "Welcome on another TeaSpeak server".to_owned(),
            )]))
            .await;
    }
}

/// El flujo COMPLETO de cambios con EJECUCIÓN INMEDIATA (sin tokens), contra
/// el fixture local.
#[tokio::test]
async fn flujo_live_completo_de_cambios_sin_tokens() {
    if requisitos().is_none() {
        return;
    }
    let (manager, sesion) = servidores();
    let client = cliente_para(sesion).await;
    // El perfil conectado (comparte la conexión EDITOR con la sesión MCP, D8).
    let state = manager.profile("local").await.expect("perfil local");
    let editor = state.guard().editor_cldbid;

    // Restos PROPIOS de ejecuciones previas (fallidas o interrumpidas).
    pre_limpieza(&state).await;

    // ---- 1. channel_create + verificación por la API ----
    let result = llamar(
        &client,
        "channel_create",
        json!({ "name": NOMBRE_CH1, "permanent": true }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "channel_create: {raw}");
    let cid1 = json_de(&result)["cid"].as_u64().expect("cid") as u32;
    assert!(cid1 > 0, "cid asignado: {raw}");
    assert!(
        canal_existe(&state, cid1).await,
        "el canal existe tras crear (vía api)"
    );
    println!("channel_create → cid={cid1}");

    // ---- 2. channel_edit (topic) + verificación por la API ----
    let result = llamar(
        &client,
        "channel_edit",
        json!({ "channel": format!("{cid1}"), "topic": "topic mcp-test 5.3" }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "channel_edit: {raw}");
    esperar(
        "el topic del canal llega al Book (notifychanneledited)",
        || async {
            state
                .api()
                .channels()
                .await
                .expect("channels")
                .iter()
                .any(|c| c.cid == cid1 && c.props.topic.as_deref() == Some("topic mcp-test 5.3"))
        },
    )
    .await;
    println!("channel_edit → topic aplicado y verificado por api.channels()");

    // ---- 3. perm_set (4 perms, uno EXCLUSIVO de TeaSpeak) + read-back ----
    let result = llamar(
        &client,
        "group_create",
        json!({ "kind": "server", "name": NOMBRE_GRUPO, "type_": 1 }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "group_create: {raw}");
    let gid = json_de(&result)["id"].as_u64().expect("id") as u32;

    let perms_4: [(&str, i64); 4] = [
        ("b_channel_create_temporary", 1),
        ("i_channel_modify_power", 75),
        ("b_client_music_create_temporary", 1), // exclusivo TeaSpeak
        ("b_playlist_create", 1),               // exclusivo TeaSpeak
    ];
    // 4 entradas: camino DIRECTO (ya sin umbral ni plan: cualquier cuenta va
    // directa).
    let result = llamar(
        &client,
        "perm_set",
        json!({
            "target_type": "server_group",
            "group": format!("{gid}"),
            "perms": perms_4.iter().map(|(n, v)| json!({ "name": n, "value": v })).collect::<Vec<_>>(),
        }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "perm_set: {raw}");
    let salida_ps = json_de(&result);
    assert_eq!(
        salida_ps.get("applied").and_then(Value::as_u64),
        Some(4),
        "4 entradas van por el camino directo: {salida_ps}"
    );
    assert!(salida_ps.get("plan").is_none_or(|p| p.is_null()));
    // Read-back directo por la API.
    let stored = state
        .api()
        .permissions(&PermTarget::ServerGroup { sgid: gid })
        .await
        .expect("read-back de permisos");
    for (name, value) in perms_4 {
        assert!(
            stored
                .iter()
                .any(|p| p.name == name && p.value.raw() == value),
            "{name}={value} no está en el read-back: {stored:?}"
        );
    }
    println!("perm_set → 4 perms (incl. b_client_music_create_temporary) verificados por api");

    // ---- 4. perm_remove: dry_run (permiso intacto) → ejecución directa ----
    let preview = preview_destructiva(
        &client,
        "perm_remove",
        json!({
            "target_type": "server_group",
            "group": format!("{gid}"),
            "names": ["b_playlist_create"],
        }),
    )
    .await;
    assert!(
        preview["preview"]["current_values"][0]["name"] == "b_playlist_create",
        "el preview muestra el valor actual: {preview}"
    );
    assert!(
        state
            .api()
            .permissions(&PermTarget::ServerGroup { sgid: gid })
            .await
            .unwrap()
            .iter()
            .any(|p| p.name == "b_playlist_create"),
        "el dry-run NO debe tocar el permiso"
    );
    println!("perm_remove dry_run → preview sin efecto (permiso intacto)");

    let salida = ejecutar_destructiva(
        &client,
        "perm_remove",
        json!({
            "target_type": "server_group",
            "group": format!("{gid}"),
            "names": ["b_playlist_create"],
        }),
    )
    .await;
    assert_eq!(salida["preview"]["op"], "perm_remove", "{salida}");
    assert_eq!(salida["result"]["removed"], 1, "{salida}");
    assert!(
        !state
            .api()
            .permissions(&PermTarget::ServerGroup { sgid: gid })
            .await
            .unwrap()
            .iter()
            .any(|p| p.name == "b_playlist_create"),
        "tras la ejecución el permiso desaparece"
    );
    println!("perm_remove → ejecución directa verificada por read-back");

    // ---- 5. token_create + token_list + G2 hacia el grupo protegido ----
    let result = llamar(
        &client,
        "token_create",
        json!({
            "kind": "server",
            "group": format!("{gid}"),
            "description": DESC_TOKEN,
        }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "token_create: {raw}");
    let token_creado = json_de(&result)["token"]
        .as_str()
        .expect("token")
        .to_owned();
    let tokens = token_list_core(state.api()).await.expect("token_list");
    assert!(
        tokens.tokens.iter().any(|t| t.token == token_creado),
        "token_list muestra la key creada"
    );
    println!("token_create + token_list verificados");
    // G2: crear una key hacia el grupo protegido → bloque visible.
    let protegido = state.guard().protected_server_groups.first().copied();
    if let Some(protegido) = protegido {
        llamar_error(
            &client,
            "token_create",
            json!({
                "kind": "server",
                "group": format!("{protegido}"),
                "description": format!("{PREFIX} forbidden"),
            }),
            "G2",
        )
        .await;
        println!("token_create hacia protegido (sgid {protegido}) → bloqueado por G2");
    }

    // ---- 6. group_add_client + group_remove_client (ejecución directa) ----
    let result = llamar(
        &client,
        "group_add_client",
        json!({ "group": format!("{gid}"), "client": format!("{editor}") }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "group_add_client: {raw}");
    assert_eq!(json_de(&result)["cldbid"], editor, "{raw}");

    let salida = ejecutar_destructiva(
        &client,
        "group_remove_client",
        json!({ "group": format!("{gid}"), "client": format!("{editor}") }),
    )
    .await;
    assert_eq!(salida["preview"]["op"], "group_remove_client", "{salida}");
    assert_eq!(salida["preview"]["cldbid"], editor, "{salida}");
    assert_eq!(salida["result"]["removed"], true, "{salida}");
    println!("group_add_client + group_remove_client (directos) verificados");

    // ---- 7. channel_delete: dry_run (canal intacto; la ejecución directa
    // completa se demuestra en el paso 9 con ch1) ----
    let result = llamar(
        &client,
        "channel_create",
        json!({ "name": NOMBRE_CH2, "permanent": true }),
    )
    .await;
    let cid2 = json_de(&result)["cid"].as_u64().expect("cid") as u32;
    let preview = preview_destructiva(
        &client,
        "channel_delete",
        json!({ "channel": format!("{cid2}") }),
    )
    .await;
    assert_eq!(preview["preview"]["op"], "channel_delete", "{preview}");
    assert_eq!(preview["preview"]["cid"], cid2, "{preview}");
    assert!(
        canal_existe(&state, cid2).await,
        "el dry-run de channel_delete NO debe borrar el canal"
    );
    println!("channel_delete dry_run → el canal {cid2} SIGUE (sin efecto)");

    // ---- 8. channel_move + channel_group_assign (seguras) ----
    let result = llamar(
        &client,
        "channel_create",
        json!({ "name": NOMBRE_CH3, "permanent": true }),
    )
    .await;
    let cid3 = json_de(&result)["cid"].as_u64().expect("cid") as u32;
    let result = llamar(
        &client,
        "channel_move",
        json!({ "channel": format!("{cid3}"), "new_parent": format!("{cid2}") }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "channel_move: {raw}");
    assert_eq!(json_de(&result)["parent"], cid2, "{raw}");

    let result = llamar(
        &client,
        "group_create",
        json!({ "kind": "channel", "name": NOMBRE_CG }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "group_create canal: {raw}");
    let cgid = json_de(&result)["id"].as_u64().expect("id") as u32;
    let result = llamar(
        &client,
        "channel_group_assign",
        json!({
            "channel_group": format!("{cgid}"),
            "channel": format!("{cid3}"),
            "client": format!("{editor}"),
        }),
    )
    .await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "channel_group_assign: {raw}");
    assert_eq!(json_de(&result)["cgid"], cgid, "{raw}");
    println!("channel_move + channel_group_assign verificados");

    // ---- 9. channel_delete: EJECUCIÓN DIRECTA (con pre-snapshot) ----
    let salida = ejecutar_destructiva(
        &client,
        "channel_delete",
        json!({ "channel": format!("{cid1}"), "force": true }),
    )
    .await;
    assert_eq!(salida["preview"]["op"], "channel_delete", "{salida}");
    assert_eq!(salida["result"]["deleted"], true, "{salida}");
    assert_eq!(salida["result"]["cid"], cid1, "{salida}");
    esperar(
        "el canal desaparece del Book (notifychanneldeleted)",
        || async { !canal_existe(&state, cid1).await },
    )
    .await;
    println!(
        "channel_delete directo → canal {cid1} borrado (verificado por api.channels()), \
         pre-snapshot: {}",
        salida["auto_snapshot"].as_str().unwrap_or("?")
    );

    // ---- 10. server_edit: EJECUCIÓN DIRECTA (todo server_edit es destructivo) ----
    let welcome_original = state
        .api()
        .server_info()
        .await
        .expect("server_info")
        .welcome;
    let salida = ejecutar_destructiva(
        &client,
        "server_edit",
        json!({ "settings": { "virtualserver_welcomemessage": format!("{PREFIX} welcome check 5.3") } }),
    )
    .await;
    assert_eq!(salida["preview"]["op"], "server_edit", "{salida}");
    assert_eq!(
        salida["preview"]["changes"][0]["key"], "virtualserver_welcomemessage",
        "el preview muestra el cambio: {salida}"
    );
    assert_eq!(
        salida["result"]["edited"],
        json!(["virtualserver_welcomemessage"]),
        "{salida}"
    );
    // QUIRK TeaSpeak/bed-conn: el Book captura las propiedades del servidor
    // en el `initserver` de la conexión y NO procesa `notifyserveredited`,
    // así que un server_info posterior EN LA MISMA conexión sigue viendo el
    // welcome viejo. La prueba del efecto directo es el resultado de la
    // propia tool (`edited`); el valor nuevo lo verá la SIGUIENTE conexión
    // (así lo comprueba el barrido de `pre_limpieza` en cada corrida).
    println!(
        "server_edit directo aplicado (pre-snapshot: {})",
        salida["auto_snapshot"].as_str().unwrap_or("?")
    );

    // ---- 11. G2 en la EJECUCIÓN: borrar el grupo protegido ----
    if let Some(protegido) = protegido {
        // La llamada YA falla con el bloque G2 (guard pre-flight: NADA llegó
        // al servidor y el estado queda intacto).
        let msg = llamar_error(
            &client,
            "group_delete",
            json!({ "kind": "server", "group": format!("{protegido}"), "force": true }),
            "G2",
        )
        .await;
        assert!(msg.contains("Spanish"), "bilingüe: {msg}");
        // El grupo protegido sigue existiendo.
        assert!(
            state
                .api()
                .server_groups()
                .await
                .unwrap()
                .iter()
                .any(|g| g.id == protegido),
            "el grupo protegido {protegido} sigue existiendo"
        );
        println!(
            "group_delete del protegido (sgid {protegido}) → bloqueado por G2, estado intacto"
        );
    }

    // ---- 12. token_delete: EJECUCIÓN DIRECTA (la key desaparece) ----
    let salida =
        ejecutar_destructiva(&client, "token_delete", json!({ "token": token_creado })).await;
    assert_eq!(salida["preview"]["op"], "token_delete", "{salida}");
    assert_eq!(salida["result"]["deleted"], true, "{salida}");
    assert!(
        !token_list_core(state.api())
            .await
            .expect("token_list")
            .tokens
            .iter()
            .any(|t| t.token == token_creado),
        "la key desapareció de tokenlist"
    );
    println!("token_delete directo y verificado");

    // ---- 13. LIMPIEZA: mis entidades fuera + welcome restaurado ----
    state
        .api()
        .delete_channel(cid2, true)
        .await
        .expect("borrar ch2 (+ch3, force)");
    state
        .api()
        .delete_group(GroupKind::Channel, cgid, true)
        .await
        .expect("borrar el grupo de canal");
    state
        .api()
        .delete_group(GroupKind::Server, gid, true)
        .await
        .expect("borrar el grupo de servidor");
    // Welcome restaurado al valor original (api directa; guards activos).
    state
        .api()
        .server_edit(&BTreeMap::from([(
            "virtualserver_welcomemessage".to_owned(),
            welcome_original,
        )]))
        .await
        .expect("restaurar el welcome");

    // Scan fresco: NINGUNO de mis nombres sigue existiendo.
    esperar("mis canales desaparecen del Book", || async {
        cid_por_nombre(&state, NOMBRE_CH1).await.is_none()
            && cid_por_nombre(&state, NOMBRE_CH2).await.is_none()
            && cid_por_nombre(&state, NOMBRE_CH3).await.is_none()
    })
    .await;
    let grupos_restantes: Vec<Group> = state
        .api()
        .server_groups()
        .await
        .unwrap()
        .into_iter()
        .chain(state.api().channel_groups().await.unwrap())
        .filter(|g| g.name == NOMBRE_GRUPO || g.name == NOMBRE_CG)
        .collect();
    assert!(
        grupos_restantes.is_empty(),
        "grupos propios sobrantes: {grupos_restantes:?}"
    );
    let tokens_sobrantes: Vec<String> = token_list_core(state.api())
        .await
        .expect("token_list")
        .tokens
        .iter()
        .filter(|t| t.description == DESC_TOKEN)
        .map(|t| t.token.clone())
        .collect();
    assert!(
        tokens_sobrantes.is_empty(),
        "tokens propios sobrantes: {tokens_sobrantes:?}"
    );
    println!("limpieza completa: mis entidades fuera, welcome restaurado");

    // ---- 14. AUDITORÍA: audit.jsonl referencia la PROPIA tool ----
    // (sin `plan_apply` ni tokens: cada destructiva audita con su nombre;
    // los secretos quedan redactados al escribir, 3.6).
    let audit_path = data_dir()
        .join("profiles")
        .join("local")
        .join("audit.jsonl");
    let contenido = std::fs::read_to_string(&audit_path)
        .unwrap_or_else(|e| panic!("leer {}: {e}", audit_path.display()));
    let lineas: Vec<&str> = contenido.lines().filter(|l| !l.is_empty()).collect();
    assert!(!lineas.is_empty(), "audit.jsonl no puede estar vacío");
    let ultima_borrado = lineas
        .iter()
        .rev()
        .find(|l| l.contains("\"tool\":\"channel_delete\""))
        .unwrap_or_else(|| panic!("ninguna línea de channel_delete en audit.jsonl"));
    assert!(
        ultima_borrado.contains("\"outcome\":\"Ok\""),
        "la última línea de channel_delete es Ok: {ultima_borrado}"
    );
    assert!(
        ultima_borrado.contains("\"session_id\""),
        "la línea lleva la sesión MCP: {ultima_borrado}"
    );
    // Evidencia del FAIL por G2 (bloque visible en la propia llamada).
    assert!(
        lineas
            .iter()
            .any(|l| l.contains("\"tool\":\"group_delete\"") && l.contains("G2")),
        "debe existir un evento de group_delete que registre el bloque G2"
    );
    println!("AUDIT (última línea de channel_delete):\n{ultima_borrado}");

    client.cancel().await.expect("cancelar cliente");
}
