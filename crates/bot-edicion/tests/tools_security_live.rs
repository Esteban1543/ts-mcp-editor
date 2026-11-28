//! Tests EN VIVO de las tools de seguridad (tarea 5.5) contra el fixture
//! TeaSpeak local (`teaspeak:9987`), perfil `local` YA ENROLADO en
//! `./.data/bot-edicion/` (harness de `server_live.rs`, tarea 5.1).
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 \
//!     tools_security_live --nocapture
//! ```
//!
//! * `--test-threads=1`: el fixture se comparte.
//! * test_mode OFF para `local` (sin `BOT_EDICION_TEST_MODE`): la
//!   plantilla social crea canales SIN prefijo `[mcp-test]` ("Charla",
//!   "Musica"…) — válido en `local` y exigible al restore.
//!
//! EL CORAZÓN: el ROUND-TRIP COMPLETO a través de las tools (ejecución
//! INMEDIATA, sin tokens de confirmación ni `plan_apply`):
//!
//! 1. `snapshot_create` (manual, pre-plantilla);
//! 2. `template_apply {social, merge}` EJECUTA YA (la salida lleva el
//!    pre-snapshot automático `auto-<millis>.json` — visible en
//!    `snapshot_list`);
//! 3. los canales de la plantilla EXISTEN (channels() fresco);
//! 4. `snapshot_restore {latest}` EJECUTA YA (el auto pre-snapshot de la
//!    plantilla = el estado ANTES; el restore escribe el suyo) → borrados
//!    que pasan G1 (el canal por defecto nunca se toca);
//! 5. los canales de la plantilla DESAPARECEN y no queda NINGÚN resto
//!    (barrido final);
//! 6. `template_list` (las tres embebidas), `snapshot_diff` (una línea
//!    citada) y `audit_query` con los eventos de `template_apply` (uno
//!    citado).
#![cfg(feature = "live")]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bed_core::api::ServerApi as _;

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use serde_json::{Value, json};

use bot_edicion::server::{BotServer, ConnectedProfile, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Canales raíz de la plantilla social (sus hijos van dentro): los nombres
/// propietarios de ESTE test — el barrido inicial/final toca SÓLO éstos.
const CANALES_PLANTILLA: [&str; 4] = ["Charla", "Charla general", "Charla tranquila", "Musica"];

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

/// Llama una tool y EXIGE que NO sea error; devuelve su JSON.
async fn llamar_ok(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> Value {
    let result = llamar(client, tool, args).await;
    let raw = texto_de(&result);
    assert!(result.is_error != Some(true), "'{tool}' falló: {raw}");
    json_de(&result)
}

/// Espera (poll) a que una condición sobre el estado del servidor se cumpla.
async fn esperar<F, Fut>(que: &str, mut cond: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if cond().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timeout (10 s) esperando: {que}");
}

/// Cid del canal con ese nombre EXACTO (vía api, lectura fresca).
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

/// Barrido de restos PROPIOS de ejecuciones previas (idempotente): SÓLO los
/// canales de la plantilla social (fuerza = arrastra los hijos).
async fn pre_limpieza(state: &Arc<ConnectedProfile>) {
    for raiz in ["Charla", "Musica"] {
        if let Some(cid) = cid_por_nombre(state, raiz).await {
            let _ = state.api().delete_channel(cid, true).await;
        }
    }
}

/// Ejecuta una op destructiva multi-paso (modelo nuevo: ejecución
/// INMEDIATA, sin tokens ni `plan_apply`) y exige la forma de salida
/// `DestructiveOutput`: `executed=true`, reporte del plan sin fallos y
/// `auto_snapshot` (`auto-<millis>.json`) escrito ANTES. Devuelve el JSON.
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
    assert!(
        salida["result"]["failed"].is_null(),
        "el plan aplicó sin fallos: {}",
        salida["result"]
    );
    assert!(
        salida["result"]["applied"].as_array().is_some(),
        "pasos aplicados presentes: {salida}"
    );
    assert!(
        salida["note"]
            .as_str()
            .is_some_and(|n| n.contains("EXECUTED")),
        "nota de ejecución: {salida}"
    );
    salida
}

/// EL round-trip COMPLETO por las tools: snapshot → plantilla (merge) →
/// restore del pre-snapshot automático → nada queda. Más las citas de
/// template_list / snapshot_diff / audit_query.
///
/// (El nombre lleva `tools_security_live` para que el filtro del comando de
/// aceptación — `cargo test … -- --test-threads=1 tools_security_live` —
/// seleccione ESTE test.)
#[tokio::test]
async fn tools_security_live_round_trip_snapshot_plantilla_y_restore() {
    if requisitos().is_none() {
        return;
    }
    let (manager, sesion) = servidores();
    let client = cliente_para(sesion).await;
    // El perfil conectado (comparte la conexión EDITOR con la sesión MCP, D8).
    let state = manager.profile("local").await.expect("perfil local");

    // Restos PROPIOS de ejecuciones previas (fallidas o interrumpidas).
    pre_limpieza(&state).await;

    // ---- 1. snapshot_create (manual, ANTES de la plantilla) ----
    let snap = llamar_ok(&client, "snapshot_create", json!({})).await;
    let manual = snap["snapshot"]
        .as_str()
        .expect("nombre del snapshot")
        .to_owned();
    assert!(manual.ends_with(".json"));
    assert!(snap["channels"].as_u64().expect("channels") > 0);
    println!(
        "snapshot_create → {} ({} canales, {} bytes)",
        manual, snap["channels"], snap["bytes"]
    );

    // ---- 2. template_list: las tres embebidas (cita) ----
    let listado = llamar_ok(&client, "template_list", json!({})).await;
    let nombres: Vec<String> = listado["templates"]
        .as_array()
        .expect("templates")
        .iter()
        .filter(|t| t["source"] == "embedded")
        .map(|t| t["name"].as_str().expect("name").to_owned())
        .collect();
    for esperado in ["Gamer community", "Clan server", "Social & music"] {
        assert!(
            nombres.iter().any(|n| n == esperado),
            "falta la embebida '{esperado}': {nombres:?}"
        );
    }
    println!("template_list → embebidas: {nombres:?}");

    // ---- 3. template_apply {social, merge}: EJECUCIÓN DIRECTA ----
    let apply = ejecutar_destructiva(
        &client,
        "template_apply",
        json!({ "template": "social", "mode": "merge" }),
    )
    .await;
    let preview = &apply["preview"];
    let steps = preview["steps"].as_u64().expect("steps");
    assert!(steps >= 5, "la social crea 4 canales + perms: {preview}");
    assert_eq!(
        preview["destructive_steps"].as_u64(),
        Some(0),
        "merge jamás borra: {preview}"
    );
    let aplicados = apply["result"]["applied"].as_array().map(Vec::len);
    println!(
        "template_apply social (merge) → {steps} pasos, aplicados: {aplicados:?}, \
         pre-snapshot: {}",
        apply["auto_snapshot"].as_str().unwrap_or("?")
    );

    // El pre-snapshot AUTOMÁTICO (auto-<millis>.json) está LISTADO: el
    // restore lo usará como "latest".
    let snapshots = llamar_ok(&client, "snapshot_list", json!({})).await;
    let autos: Vec<String> = snapshots["snapshots"]
        .as_array()
        .expect("snapshots")
        .iter()
        .filter(|s| s["auto"] == true)
        .map(|s| s["name"].as_str().expect("name").to_owned())
        .collect();
    assert!(
        autos.iter().any(|name| name.starts_with("auto-")),
        "el pre-snapshot automático debe estar listado: {snapshots}"
    );

    // ---- 4. los canales de la plantilla EXISTEN (lectura fresca) ----
    esperar(
        "los canales de la plantilla existen en el árbol",
        || async {
            let canales = state.api().channels().await.expect("channels");
            CANALES_PLANTILLA
                .iter()
                .all(|nombre| canales.iter().any(|c| &c.name == nombre))
        },
    )
    .await;
    for nombre in CANALES_PLANTILLA {
        assert!(
            cid_por_nombre(&state, nombre).await.is_some(),
            "falta el canal '{nombre}' de la plantilla"
        );
    }
    println!("plantilla aplicada: {CANALES_PLANTILLA:?} existen (vía channels())");

    // ---- 5. snapshot_restore {latest}: EJECUCIÓN DIRECTA ----
    // "latest" = el auto pre-snapshot de la plantilla (paso 3) = el estado
    // ANTES de ella. Los borrados del plan pasan G1 (el canal por defecto y
    // sus ancestros jamás se tocan; la plantilla no lo cubre).
    let apply =
        ejecutar_destructiva(&client, "snapshot_restore", json!({ "snapshot": "latest" })).await;
    let preview = &apply["preview"];
    assert_eq!(preview["op"], "snapshot_restore");
    assert!(
        preview["destructive_steps"].as_u64().expect("destructive") > 0,
        "el restore debe borrar los canales de la plantilla: {preview}"
    );
    println!(
        "snapshot_restore latest → {} pasos ({} destructivos), aplicados: {:?}, \
         pre-snapshot del restore: {}",
        preview["steps"],
        preview["destructive_steps"],
        apply["result"]["applied"].as_array().map(Vec::len),
        apply["auto_snapshot"].as_str().unwrap_or("?")
    );

    // ---- 6. los canales de la plantilla DESAPARECEN + barrido final ----
    esperar(
        "los canales de la plantilla desaparecen del árbol",
        || async {
            let canales = state.api().channels().await.expect("channels");
            CANALES_PLANTILLA
                .iter()
                .all(|nombre| canales.iter().all(|c| &c.name != nombre))
        },
    )
    .await;
    // Barrido final (lectura FRESCA): cero restos de la plantilla.
    let canales = state.api().channels().await.expect("channels");
    let restos: Vec<&str> = canales
        .iter()
        .map(|c| c.name.as_str())
        .filter(|nombre| CANALES_PLANTILLA.contains(nombre))
        .collect();
    assert!(restos.is_empty(), "restos de la plantilla: {restos:?}");
    // El canal por defecto sigue (G1): el restore nunca lo toca.
    assert!(
        canales.iter().any(|c| c.props.flag_default == Some(true)),
        "el canal por defecto sobrevive al restore (G1)"
    );
    println!(
        "restore completo: 0 restos de {CANALES_PLANTILLA:?} en {} canales (default incluido)",
        canales.len()
    );

    // ---- 7. snapshot_diff (cita de UNA línea del render) ----
    // before = snapshot manual (pre-plantilla), after = VIVO (post-restore):
    // el round-trip limpio se ve como "no changes" (ruido ajeno posible:
    // el fixture se comparte).
    let diff = llamar_ok(&client, "snapshot_diff", json!({ "before": manual })).await;
    assert_eq!(diff["before"], json!(manual));
    assert_eq!(diff["after"], "live");
    let resumen = diff["summary"].as_str().expect("summary").to_owned();
    let primera_linea = diff["rendered"]
        .as_str()
        .expect("rendered")
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    println!("snapshot_diff → summary: {resumen}");
    println!("snapshot_diff → primera línea: {primera_linea}");

    // ---- 8. audit_query: los eventos de template_apply (uno citado) ----
    let audit = llamar_ok(
        &client,
        "audit_query",
        json!({ "tool": "template_apply", "limit": 50 }),
    )
    .await;
    let eventos = audit["events"].as_array().expect("events");
    assert!(
        !eventos.is_empty(),
        "debe estar el apply de la plantilla: {}",
        audit["summary"]
    );
    // El evento citado: la tool AUDITA CON SU NOMBRE (sin plan_apply ni
    // tokens; los secretos de los argumentos siguen redactados, 3.6).
    let citado = &eventos[0];
    assert_eq!(citado["tool"], "template_apply");
    assert!(
        citado["arguments"]["template"].as_str().is_some(),
        "lleva los argumentos: {citado}"
    );
    assert!(
        citado["session_id"].as_str().is_some_and(|s| !s.is_empty()),
        "lleva la sesión MCP: {citado}"
    );
    println!(
        "audit_query template_apply → {} evento(s); uno: {}",
        eventos.len(),
        citado
    );
    println!("audit_query → {}", audit["summary"]);
}
