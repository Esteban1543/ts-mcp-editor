//! Tests EN VIVO de las tools de PROBES (tarea 5.6) contra el fixture
//! TeaSpeak local (`teaspeak:9987`), perfil `local` YA ENROLADO en
//! `./.data/bot-edicion/` (harness copiado de `tools_read_live.rs`).
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 tools_probes_live
//! ```
//!
//! * UNA conexión para TODA la batería; `--test-threads=1` (fixture
//!   compartido; el perfil `local` tiene test_mode OFF — la herramienta NO
//!   asume G5, aunque los nombres de prueba llevan el prefijo por higiene).
//! * Preparación y limpieza por la API directa (`state.api()`, guards
//!   activos): grupo `[mcp-test] probe-tool-grp` SIN
//!   `b_channel_create_temporary`, grupo `[mcp-test] probe-tool-vip` CON él
//!   (+ `i_channel_max_depth=2` y `i_channel_join_power`), canal
//!   restringido con `i_channel_needed_join_power`.
//! * El corazón: `probe_run` con 2 casos (guest DENIED/DENIED, vip
//!   ALLOWED/ALLOWED) — probes REALES desechables `Bot Edicion (TESTER-…)`
//!   —, `probe_cleanup` (swept=0: run_scenario ya limpió), el rechazo G4
//!   visible con el sgid protegido y el scan final sin `[mcp-test]`.
#![cfg(feature = "live")]

use std::path::PathBuf;
use std::sync::Arc;

use bed_core::api::ServerApi as _;
use bed_core::model::{ChannelProps, GroupKind, PermEntry, PermTarget, PermValue};

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use serde_json::{Value, json};

use bot_edicion::server::{BotServer, ConnectedProfile, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
const PREFIX: &str = "[mcp-test]";
/// Grupo SIN `b_channel_create_temporary` (el "invitado" del caso guest).
const GRUPO_GUEST: &str = "[mcp-test] probe-tool-grp";
/// Grupo CON `b_channel_create_temporary` (+ max_depth 2, join power y los
/// `b_channel_join_*` del tipo del canal restringido).
const GRUPO_VIP: &str = "[mcp-test] probe-tool-vip";
/// Canal restringido SEMI-PERMANENTE por `i_channel_needed_join_power` (el
/// caso guest NO puede entrar; el vip SÍ).
const CANAL_LOCKED: &str = "[mcp-test] probe-tool-locked";
/// Canal que las acciones CreateChannel de los casos intentan crear (el
/// cleanup del probe lo borra: lo sigue track_channel de 4.3).
const CANAL_CREADO: &str = "[mcp-test] probe-tool-made";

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

/// Llama una tool y exige éxito; devuelve (json, texto crudo).
async fn llamar_ok(
    client: &RunningService<rmcp::RoleClient, ()>,
    tool: &str,
    args: Value,
) -> (Value, String) {
    let result = llamar(client, tool, args).await;
    let raw = texto_de(&result);
    assert!(
        result.is_error != Some(true),
        "{tool} devolvió error: {raw}"
    );
    (json_de(&result), raw)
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

/// Permiso rápido (sin negado/skip).
fn perm(name: &str, value: i64) -> PermEntry {
    PermEntry {
        name: name.to_owned(),
        id: None,
        value: PermValue::Int(value),
        negated: false,
        skip: false,
    }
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

/// Barrido de restos PROPIOS de ejecuciones previas (idempotente,
/// tolerante a fallos): SÓLO los nombres de este test.
async fn pre_limpieza(state: &Arc<ConnectedProfile>) {
    if let Some(cid) = cid_por_nombre(state, CANAL_LOCKED).await {
        let _ = state.api().delete_channel(cid, true).await;
    }
    for nombre in [GRUPO_GUEST, GRUPO_VIP] {
        if let Ok(grupos) = state.api().server_groups().await
            && let Some(id) = grupos.into_iter().find(|g| g.name == nombre).map(|g| g.id)
        {
            let _ = state.api().delete_group(GroupKind::Server, id, true).await;
        }
    }
}

/// Las acciones compartidas por los dos casos: crear canal + entrar al
/// canal restringido (JSON en el esquema serde EXACTO de 4.3).
fn acciones_de_caso() -> Value {
    json!([
        {
            "CreateChannel": {
                "name": CANAL_CREADO,
                "parent": null,
                "permanent": false
            }
        },
        {
            "JoinChannel": {
                "path": CANAL_LOCKED,
                "password": null
            }
        }
    ])
}

/// El flujo COMPLETO de probes en vivo: preparación por api(), probe_run
/// con dos casos (guest denegado, vip permitido), probe_cleanup, el
/// rechazo G4 visible y la limpieza total con scan `[mcp-test]` en cero.
#[tokio::test]
async fn probes_run_cleanup_y_g4_en_vivo() {
    if requisitos().is_none() {
        return;
    }
    let (manager, sesion) = servidores();
    let client = cliente_para(sesion).await;
    // El perfil conectado (comparte la conexión EDITOR con la sesión, D8).
    let state = manager.profile("local").await.expect("perfil local");

    // ---- preparación por api(): grupos + canal restringido ----
    pre_limpieza(&state).await;
    let sgid_guest = state
        .api()
        .create_group(GroupKind::Server, GRUPO_GUEST, Some(1))
        .await
        .expect("grupo guest (sin b_channel_create_temporary)");
    let sgid_vip = state
        .api()
        .create_group(GroupKind::Server, GRUPO_VIP, Some(1))
        .await
        .expect("grupo vip");
    state
        .api()
        .set_permissions(
            &PermTarget::ServerGroup { sgid: sgid_vip },
            &[
                perm("b_channel_create_temporary", 1),
                perm("i_channel_max_depth", 2),
                perm("i_channel_join_power", 75),
                // TeaSpeak exige b_channel_join_<tipo> para ENTRAR a un
                // canal; el Guest base no los trae (hallazgo de esta
                // prueba) y el canal restringido es semi-permanente.
                perm("b_channel_join_semi_permanent", 1),
                perm("b_channel_join_permanent", 1),
                perm("b_channel_join_temporary", 1),
            ],
        )
        .await
        .expect("permisos del grupo vip");
    let props = ChannelProps {
        flag_semi_permanent: Some(true),
        ..ChannelProps::default()
    };
    let cid_locked = state
        .api()
        .create_channel(CANAL_LOCKED, None, &props)
        .await
        .expect("canal restringido");
    state
        .api()
        .set_permissions(
            &PermTarget::Channel { cid: cid_locked },
            &[perm("i_channel_needed_join_power", 30)],
        )
        .await
        .expect("permiso del canal restringido");
    println!(
        "prep: guest sgid={sgid_guest} (sin create) · vip sgid={sgid_vip} (con create) · \
         canal restringido cid={cid_locked} (needed_join_power=30)"
    );

    // ---- probe_run: guest [denied, denied] + vip [allowed, allowed] ----
    let args = json!({
        "cases": [
            {
                "name": "guest",
                "as_server_groups": [],
                "actions": acciones_de_caso(),
                "expect": ["denied", "denied"],
            },
            {
                "name": "vip",
                "as_server_groups": [sgid_vip],
                "actions": acciones_de_caso(),
                "expect": ["allowed", "allowed"],
            },
        ]
    });
    let (value, raw) = llamar_ok(&client, "probe_run", args).await;
    println!("probe_run (live):\n{raw}");
    let results = value["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "dos casos: {raw}");
    assert_eq!(results[0]["case"], "guest", "{raw}");
    assert_eq!(results[1]["case"], "vip", "{raw}");
    assert_eq!(
        results[0]["pass"],
        true,
        "guest debe PASAR (denied/denied): {}",
        serde_json::to_string(&results[0]).expect("serializar")
    );
    assert_eq!(
        results[1]["pass"],
        true,
        "vip debe PASAR (allowed/allowed): {}",
        serde_json::to_string(&results[1]).expect("serializar")
    );
    assert!(
        value["summary"]
            .as_str()
            .is_some_and(|s| s.contains("2 passed")),
        "summary con 2 passed: {raw}"
    );

    // La tabla lleva el permiso que faltó en una fila DENIED + QUOTE.
    let guest_rows = results[0]["rows"].as_array().expect("rows");
    let denied = guest_rows
        .iter()
        .find(|row| row["perm"].is_string())
        .unwrap_or_else(|| panic!("ninguna fila DENIED lleva permiso: {raw}"));
    let permiso = denied["perm"].as_str().expect("perm").to_owned();
    println!(
        "QUOTE fila DENIED: {}",
        serde_json::to_string(denied).expect("serializar")
    );
    let rendered = value["rendered"].as_str().expect("rendered");
    assert!(
        rendered.contains(&permiso),
        "la tabla nombra el permiso '{permiso}'"
    );
    let linea = rendered
        .lines()
        .find(|l| l.contains(&permiso))
        .expect("línea de la tabla con el permiso");
    println!("QUOTE tabla probe_run (1 línea): {linea}");

    // ---- probe_cleanup: run_scenario ya limpió → swept=0 ----
    let (value, raw) = llamar_ok(&client, "probe_cleanup", json!({})).await;
    println!("probe_cleanup (live):\n{raw}");
    assert_eq!(
        value["swept"], 0,
        "los probes ya se limpiaron en run_scenario: {raw}"
    );
    assert_eq!(value["live_probes_remaining"], 0, "sin probes vivas: {raw}");
    println!(
        "QUOTE probe_cleanup summary: {}",
        value["summary"].as_str().expect("summary")
    );

    // ---- G4 EN VIVO: un caso con el grupo protegido → error visible ----
    let sa = state
        .api()
        .server_groups()
        .await
        .expect("server_groups")
        .into_iter()
        .find(|g| g.name == "Server Admin" && g.type_ == Some(1))
        .expect("Server Admin normal (type 1)");
    assert!(
        state.guard().protected_server_groups.contains(&sa.id),
        "el Server Admin normal (sgid {}) está protegido (G2/G4)",
        sa.id
    );
    let args = json!({
        "cases": [
            {
                "name": "g4",
                "as_server_groups": [sa.id],
                "actions": ["RequestTalkPower"],
                "expect": "any",
            }
        ]
    });
    let result = llamar(&client, "probe_run", args).await;
    let raw = texto_de(&result);
    assert_eq!(
        result.is_error,
        Some(true),
        "G4 debe ser un error visible: {raw}"
    );
    assert!(raw.contains("G4"), "el mensaje nombra la regla: {raw}");
    assert!(
        raw.contains(&sa.id.to_string()),
        "el mensaje nombra el sgid protegido {}: {raw}",
        sa.id
    );
    println!("QUOTE G4 (sgid {}): {raw}", sa.id);

    // ---- limpieza: los dos grupos + el canal restringido ----
    state
        .api()
        .delete_group(GroupKind::Server, sgid_guest, true)
        .await
        .expect("borrar el grupo guest");
    state
        .api()
        .delete_group(GroupKind::Server, sgid_vip, true)
        .await
        .expect("borrar el grupo vip");
    state
        .api()
        .delete_channel(cid_locked, true)
        .await
        .expect("borrar el canal restringido");

    // ---- scan fresco: CERO `[mcp-test]` en canales y grupos (quote) ----
    let canales = state.api().channels().await.expect("channels");
    let grupos: Vec<String> = state
        .api()
        .server_groups()
        .await
        .expect("server_groups")
        .into_iter()
        .chain(state.api().channel_groups().await.expect("channel_groups"))
        .map(|g| g.name)
        .collect();
    let (n_canales, n_grupos) = (canales.len(), grupos.len());
    let restos: Vec<String> = canales
        .iter()
        .map(|c| c.name.clone())
        .chain(grupos)
        .filter(|name| name.contains(PREFIX))
        .collect();
    assert!(
        restos.is_empty(),
        "restos '{PREFIX}' tras la limpieza: {restos:?}"
    );
    println!(
        "QUOTE scan final: 0 restos '{PREFIX}' ({n_canales} canal(es) y {n_grupos} \
         grupo(s) revisados)"
    );

    client.cancel().await.expect("cancelar cliente");
}
