//! Tests EN VIVO de las tools de CONEXIÓN (0.3.0, ola 3): `server_connect`,
//! `server_disconnect`, el peek de `connection_status`, la reconexión
//! automática y la desconexión por inactividad (`spawn_idle_watcher`),
//! contra el fixture TeaSpeak local (`teaspeak:9987`) con el perfil `local`
//! YA ENROLADO en `./.data/bot-edicion/`. Arnés copiado de
//! `tools_read_live.rs`: cliente MCP in-process sobre duplex.
//!
//! Ejecución (desde la raíz del proyecto):
//!
//! ```text
//! docker compose -f compose.dev.yaml run --rm \
//!   -e BOT_EDICION_LIVE_PROFILE=local dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 tools_conn_live
//! ```
//!
//! * `--test-threads=1`: los tests comparten el fixture (ventana 521 de
//!   clones); cada test construye SU PROPIO manager in-process, así que la
//!   secuencia es conectar → (des)conectar → terminar.
//! * Sin `BOT_EDICION_MASTER_KEY` o sin el perfil `local` enrolado, los
//!   tests se SALTAN con el motivo impreso.
//! * El camino de KEY FRESCA (enrol de un servidor NUEVO desde la tool) es
//!   el único que consume la key del entorno (`BOT_EDICION_PRIVILEGE_KEY`).
//! * Los tests de RE-ENROL (0.3.1) MINTean sus propias keys con
//!   `token_create` desde la conexión admin del fixture (patrón de
//!   `tools_changes_live.rs`) hacia un grupo de test `[mcp-test]`; cada
//!   perfil desechable vive en un data dir TEMPORAL propio y simula el
//!   «server reset» quitando al bot del grupo desde la conexión admin
//!   (`group_remove_client`).
//! * La privilege key es un secreto de un solo uso (D7): NINGÚN test
//!   imprime su valor ni lo incluye en aserciones. Los canarios D7 corren
//!   ANTES de cualquier `println!` del resultado y sus mensajes jamás
//!   ecoan el contenido crudo (M1 del review 0.3.1: un fallo o un log
//!   nunca puede ser el vector de fuga de la key).
#![cfg(feature = "live")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rmcp::ServiceExt as _;
use rmcp::model::CallToolRequestParams;
use serde_json::Value;

use bot_edicion::server::{BotServer, ProfileManager};

const MASTER_KEY_ENV: &str = "BOT_EDICION_MASTER_KEY";
/// Clave de un solo uso para el camino KEY FRESCA (su PRESENCIA habilita el
/// caso; su valor jamás se imprime).
const PRIVILEGE_KEY_ENV: &str = "BOT_EDICION_PRIVILEGE_KEY";
/// Nombre del perfil del fixture local (el que enrolló `cli_live`).
const PERFIL_LOCAL: &str = "local";
/// Canario para la key NO consumida en un perfil existente: si apareciera
/// en la salida (o en la nota) el test FALLA.
const KEY_CANARIA: &str = "KEY-CANARIA-de-prueba-no-consumida-4f3a";
/// Nombre del perfil desechable del re-enrol (0.3.1; data dir TEMPORAL).
const PERFIL_REENROLL: &str = "conn-reenroll";
/// Prefijo de nickname del perfil desechable (≤ 21 chars para que el
/// nickname completo «<prefijo> (EDITOR)» quepa en los 30 del protocolo;
/// prefijo de test para distinguirlo del EDITOR del fixture).
const PREFIJO_REENROLL: &str = "[mcp-test] rr";
/// Grupo de servidor de prueba que la key de re-enrol otorga (G5/disciplina
/// del arnés: prefijo de test).
const GRUPO_TEST: &str = "[mcp-test] rr";
/// Grupo «base» del arnés: le da al bot el `b_virtualserver_servergroup_list`
/// que el Guest del fixture NO tiene. Sin él, la conexión con guard ni
/// siquiera se puede preparar (2568 en `servergrouplist`, la unión G2 de
/// `connect_profile`) y los caminos de NOTA (caso B) serían inejercitables
/// contra el fixture. El síntoma REAL del reset (guest puro, sin ningún
/// grupo) se ejercita en el caso A parte 3 quitando AMBOS grupos.
const GRUPO_BASE: &str = "[mcp-test] rr base";
/// Descripción de las keys minteadas (para el barrido de pre-limpieza).
const DESC_TOKEN: &str = "[mcp-test] rr reenroll";
/// Plazo máximo de espera a la desconexión por inactividad (idle de 2 s +
/// margen holgado para el handshake y la ventana del fixture).
const IDLE_PLAZO: Duration = Duration::from_secs(6);

/// Data dir del proyecto (`./.data/bot-edicion`), independiente del CWD.
fn data_dir() -> PathBuf {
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
        .join(PERFIL_LOCAL)
        .join("identity.age")
        .exists()
    {
        println!(
            "SKIP: el perfil '{PERFIL_LOCAL}' no está enrolado en {} (bot-edicion enroll); \
             los tests live lo necesitan",
            data_dir().display()
        );
        return None;
    }
    Some(())
}

/// (host, port) del fixture, leídos del `profiles.toml` del data dir live
/// (la misma fuente que usa `serve`; sin números mágicos en el test).
fn host_port_del_fixture() -> (String, u16) {
    let cargados = bot_edicion::data::load_profiles(&data_dir()).expect("leer profiles.toml");
    let perfil = cargados
        .profiles
        .get(PERFIL_LOCAL)
        .unwrap_or_else(|| panic!("el perfil '{PERFIL_LOCAL}' debe existir en profiles.toml"));
    (perfil.host.clone(), perfil.port)
}

/// Manager + servidor sobre el data dir real del proyecto.
fn servidor() -> (Arc<ProfileManager>, BotServer) {
    let manager = Arc::new(ProfileManager::open(&data_dir()).expect("abrir profiles.toml"));
    let server = BotServer::new(PERFIL_LOCAL.to_owned(), Arc::clone(&manager));
    (manager, server)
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

/// Resultado blando de una llamada (sin aserciones; para errores esperados).
struct Llamada {
    value: Value,
    raw: String,
    is_error: bool,
}

/// Ejecuta una tool sin aserciones.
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

/// Directorio temporal único, borrado al soltar (también si hay pánico);
/// mismo patrón que `cli_live.rs`.
struct TempDir(PathBuf);

impl TempDir {
    fn nuevo(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("el reloj del sistema avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-conn-live-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("crear directorio temporal");
        Self(dir)
    }

    fn ruta(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------
// Arnés del RE-ENROL (0.3.1): grupo de test + keys minteadas desde la
// conexión admin del fixture (patrón de `tools_changes_live.rs`)
// ---------------------------------------------------------------------------

/// Export string de la identidad del perfil desechable (descifrada con la
/// master key). Material privado: jamás se imprime, sólo se COMPARA para
/// probar que el re-enrol conservó la MISMA identidad.
fn export_de(path: &Path, master: &str) -> String {
    let plaintext = bed_conn::secrets::AgeFileStore
        .load(path, master)
        .expect("descifrar identity.age");
    String::from_utf8(plaintext).expect("la identidad es UTF-8")
}

/// True si el array `editor_groups` del status contiene el sgid.
fn tiene_grupo(status: &Value, sgid: u32) -> bool {
    status["editor_groups"]
        .as_array()
        .is_some_and(|groups| groups.iter().any(|g| g.as_u64() == Some(sgid as u64)))
}

/// Canario D7 sobre la AUDITORÍA REAL (M5 del review 0.3.1): lee el
/// `audit.jsonl` del perfil desechable y aserta que NO contiene NINGUNA de
/// las keys pasadas. El offline ya cubre `connect_audit_arguments` (los
/// arguments son sólo host/port/profile/name); esto cierra el evento REAL
/// escrito por el enrol/re-enrol. Se llama ANTES de soltar el TempDir.
fn canario_audit_sin_keys(tmp: &TempDir, keys: &[&str]) {
    let audit = bot_edicion::data::audit_file(tmp.ruta(), PERFIL_REENROLL);
    let contenido = std::fs::read_to_string(&audit)
        .expect("audit.jsonl del perfil desechable (los enrols escriben eventos)");
    assert!(
        contenido.contains("{\""),
        "el audit.jsonl tiene eventos: {}",
        audit.display()
    );
    for key in keys {
        assert!(
            !contenido.contains(key),
            "la key NO puede aparecer en la auditoría (D7)"
        );
    }
}

/// Barrido idempotente de restos PROPIOS de ejecuciones previas: los
/// grupos de test (con members, si una corrida anterior murió) y las keys
/// con la descripción del test que no llegaron a consumirse. Los VALORES
/// de las keys que pasan por aquí jamás se imprimen (D7).
async fn pre_limpieza_reenroll(admin: &rmcp::service::RunningService<rmcp::RoleClient, ()>) {
    for grupo in [GRUPO_BASE, GRUPO_TEST] {
        let _ = llamar_blanda(
            admin,
            "group_delete",
            Some(serde_json::json!({ "kind": "server", "group": grupo, "force": true })),
        )
        .await;
    }
    let (value, _) = llamar(admin, "token_list", None).await;
    for token in value["tokens"].as_array().cloned().unwrap_or_default() {
        if token["description"] == serde_json::json!(DESC_TOKEN) {
            let _ = llamar_blanda(
                admin,
                "token_delete",
                Some(serde_json::json!({ "token": token["token"] })),
            )
            .await;
        }
    }
}

/// Mintea una privilege key NUEVA hacia el grupo (desde la conexión admin
/// del fixture). El valor sólo vive en el retorno; NINGÚN punto del test
/// lo imprime (D7).
async fn mint_key(admin: &rmcp::service::RunningService<rmcp::RoleClient, ()>, gid: u32) -> String {
    let (value, _) = llamar(
        admin,
        "token_create",
        Some(serde_json::json!({
            "kind": "server",
            "group": format!("{gid}"),
            "description": DESC_TOKEN,
        })),
    )
    .await;
    // El mensaje JAMÁS incluye la salida cruda: la key vive en ella (D7).
    assert!(
        value["token"].as_str().is_some(),
        "token_create no devolvió el campo «token» (la salida cruda no se ecoa: D7)"
    );
    value["token"].as_str().expect("token").to_owned()
}

/// Preparación común de los tests de re-enrol: conexión admin del fixture
/// conectada, grupo base (con `b_virtualserver_servergroup_list`) y grupo
/// de test creados. Devuelve (sgid del grupo de test, sgid del grupo base).
async fn preparar_reenroll(
    admin: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
) -> (u32, u32) {
    let _ = llamar(admin, "server_info", None).await; // conecta el admin
    pre_limpieza_reenroll(admin).await;

    // Grupo base + el permiso que el Guest del fixture no tiene (D6: por
    // NOMBRE; el catálogo vivo resuelve el id real del server). El MISMO
    // permiso va al grupo de test: el enrol de la tool remata con una
    // reconexión con guard (`current_connected`), y un grupo VACÍO no da
    // `b_virtualserver_servergroup_list` (id 167 en este fixture) → 2568.
    let (value, raw) = llamar(
        admin,
        "group_create",
        Some(serde_json::json!({ "kind": "server", "name": GRUPO_BASE, "type_": 1 })),
    )
    .await;
    let base_gid = value["id"].as_u64().expect("id del grupo base") as u32;
    assert!(base_gid > 0, "grupo base creado: {raw}");

    // Grupo de test (el que otorgará la privilege key).
    let (value, raw) = llamar(
        admin,
        "group_create",
        Some(serde_json::json!({ "kind": "server", "name": GRUPO_TEST, "type_": 1 })),
    )
    .await;
    let gid = value["id"].as_u64().expect("id del grupo de test") as u32;
    assert!(gid > 0, "grupo de test creado: {raw}");

    for sgid in [base_gid, gid] {
        let (value, raw) = llamar(
            admin,
            "perm_set",
            Some(serde_json::json!({
                "target_type": "server_group",
                "group": format!("{sgid}"),
                "perms": [{ "name": "b_virtualserver_servergroup_list", "value": 1 }],
            })),
        )
        .await;
        assert!(
            value.is_object() && value.get("error").is_none(),
            "perm_set del grupo {sgid}: {raw}"
        );
    }
    (gid, base_gid)
}

/// Añade al bot desechable al grupo base (membresía EXPLÍCITA en la base
/// del server: sobrevive a los re-enrols y permite reconexiones con guard
/// aunque haya perdido el grupo de test).
async fn dar_grupo_base(
    admin: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    base_gid: u32,
    cldbid: u32,
) {
    let (value, raw) = llamar(
        admin,
        "group_add_client",
        Some(serde_json::json!({
            "group": format!("{base_gid}"),
            "client": format!("{cldbid}")
        })),
    )
    .await;
    assert!(
        value.is_object() && value.get("error").is_none(),
        "group_add_client del grupo base: {raw}"
    );
}

/// Quita al bot desechable de los grupos dados DESDE la conexión admin
/// (equivalente al `servergroupdelclient` del reset real) y da un margen
/// para que el server re-resuelva los grupos.
async fn quitar_grupos(
    admin: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    sgids: &[u32],
    cldbid: u32,
) {
    for sgid in sgids {
        let (value, raw) = llamar(
            admin,
            "group_remove_client",
            Some(serde_json::json!({
                "group": format!("{sgid}"),
                "client": format!("{cldbid}")
            })),
        )
        .await;
        assert_eq!(value["executed"], true, "group_remove_client {sgid}: {raw}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
}

/// Limpieza final: perfil desechable (entrada + identidad + auditoría,
/// todo dentro del data dir TEMPORAL) y grupos de test. CONSUME ambos
/// clientes (cancel limpia el servicio MCP in-process).
async fn limpiar_reenroll(
    client: rmcp::service::RunningService<rmcp::RoleClient, ()>,
    manager: Arc<ProfileManager>,
    tmp: TempDir,
    admin: rmcp::service::RunningService<rmcp::RoleClient, ()>,
    sgids: &[u32],
) {
    client.cancel().await.expect("cancelar cliente desechable");
    drop(manager);
    drop(tmp); // borra profiles.toml + identity.age + audit del perfil
    for sgid in sgids {
        let (value, raw) = llamar(
            &admin,
            "group_delete",
            Some(serde_json::json!({
                "kind": "server",
                "group": format!("{sgid}"),
                "force": true
            })),
        )
        .await;
        assert_eq!(
            value["executed"], true,
            "group_delete del grupo de test {sgid}: {raw}"
        );
    }
    admin.cancel().await.expect("cancelar admin");
}

/// `server_connect` al fixture (perfil `local` ya enrolado) → camino
/// REUTILIZAR: `connected:true`, `already:false`, `profile` = el del
/// fixture, SIN `granted_groups` y SIN key; repetida con la conexión viva →
/// camino IDEMPOTENTE (`already:true`); `connection_status` → peek
/// `connected:true` sin reconectar.
#[tokio::test]
async fn tools_conn_live_reutiliza_perfil_local_y_es_idempotente() {
    if requisitos().is_none() {
        return;
    }
    let (manager, server) = servidor();
    let client = cliente_para(server).await;
    let (host, port) = host_port_del_fixture();
    assert_eq!(manager.connect_count(), 0, "aún no hay conexión");

    // ---- server_connect (REUSE): conecta con la identidad enrolada ----
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    println!("server_connect reuse (live):\n{raw}");
    assert_eq!(value["connected"], true, "salida: {raw}");
    assert_eq!(
        value["already"], false,
        "primera vez no es idempotente: {raw}"
    );
    assert_eq!(value["profile"], PERFIL_LOCAL, "perfil del fixture: {raw}");
    assert_eq!(value["host"], host, "host: {raw}");
    assert_eq!(value["port"], port, "port: {raw}");
    assert!(
        value.get("granted_groups").is_none(),
        "REUSE no enrola: sin granted_groups: {raw}"
    );
    assert_eq!(
        manager.connect_count(),
        1,
        "una sola conexión real (D8): {raw}"
    );

    // ---- server_connect de NUEVO (conexión viva al mismo host:port) ----
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    println!("server_connect already (live):\n{raw}");
    assert_eq!(value["connected"], true, "salida: {raw}");
    assert_eq!(value["already"], true, "idempotente: {raw}");
    assert_eq!(value["profile"], PERFIL_LOCAL, "mismo perfil: {raw}");
    assert_eq!(
        manager.connect_count(),
        1,
        "idempotente NO reconecta (D8): {raw}"
    );

    // ---- connection_status: peek SIN forzar la conexión ----
    let (value, raw) = llamar(&client, "connection_status", None).await;
    println!("connection_status (live):\n{raw}");
    assert_eq!(value["connected"], true, "peek conectado: {raw}");
    assert_eq!(value["profile"], PERFIL_LOCAL, "perfil: {raw}");
    assert_eq!(value["state"], "Connected", "estado: {raw}");

    client.cancel().await.expect("cancelar cliente");
}

/// El ciclo completo de desconexión: `server_disconnect` → CERRADA;
/// `connection_status` → `connected:false` con la nota que guía hacia
/// `server_connect`; UNA tool de lectura RECONECTA sola
/// (`connect_count` subió).
#[tokio::test]
async fn tools_conn_live_desconexion_y_reconexion_automatica() {
    if requisitos().is_none() {
        return;
    }
    let (manager, server) = servidor();
    let client = cliente_para(server).await;
    let (host, port) = host_port_del_fixture();

    // Conectar (REUSE) para tener la conexión viva.
    let (value, _) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    assert_eq!(value["connected"], true, "precondición: conectar");
    assert_eq!(manager.connect_count(), 1, "primera conexión real");

    // ---- server_disconnect: la conexión queda CERRADA ----
    let (value, raw) = llamar(&client, "server_disconnect", None).await;
    println!("server_disconnect (live):\n{raw}");
    assert_eq!(value["disconnected"], true, "salida: {raw}");
    assert_eq!(
        value["profile"], PERFIL_LOCAL,
        "perfil de la conexión cerrada: {raw}"
    );
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("reconnects automatically")),
        "nota de reconexión automática: {raw}"
    );

    // ---- connection_status SIN conexión: peek, NO reconecta ----
    let (value, raw) = llamar(&client, "connection_status", None).await;
    println!("connection_status sin conexión (live):\n{raw}");
    assert_eq!(value["connected"], false, "peek desconectado: {raw}");
    assert_eq!(value["state"], "Disconnected", "estado: {raw}");
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("server_connect")),
        "la nota guía hacia server_connect: {raw}"
    );
    assert_eq!(
        manager.connect_count(),
        1,
        "el peek NO reconecta (D8): {raw}"
    );

    // ---- UNA tool de lectura: RECONEXIÓN automática ----
    let (value, raw) = llamar(&client, "server_info", None).await;
    println!("server_info tras disconnect (live):\n{raw}");
    assert!(
        value["version"].as_str().is_some_and(|v| !v.is_empty()),
        "la tool reconectó sola: {raw}"
    );
    assert_eq!(
        manager.connect_count(),
        2,
        "la reconexión automática sube el contador (D8): {raw}"
    );

    // ---- server_connect de nuevo: ahora ES idempotente (ya conectado) ----
    let (value, _) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    assert_eq!(value["already"], true, "ya está conectado al fixture");

    client.cancel().await.expect("cancelar cliente");
}

/// `server_connect` con `privilege_key` sobre un perfil EXISTENTE (el
/// fixture): la key NO se consume — la `note` lo indica y el valor del
/// canario NO aparece en NINGÚN punto de la salida (D7).
#[tokio::test]
async fn tools_conn_live_key_en_perfil_existente_no_se_consume() {
    if requisitos().is_none() {
        return;
    }
    let (_manager, server) = servidor();
    let client = cliente_para(server).await;
    let (host, port) = host_port_del_fixture();

    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": host,
            "port": port,
            "privilege_key": KEY_CANARIA,
        })),
    )
    .await;
    // D7 PRIMERO: si la key se filtrara a la salida, el test falla ANTES de
    // imprimir nada (el mensaje no ecoa el contenido).
    assert!(
        !raw.contains(KEY_CANARIA),
        "la key NO puede aparecer en la salida (D7)"
    );
    println!("server_connect reuse con key (live):\n{raw}");
    assert_eq!(value["connected"], true, "salida: {raw}");
    assert_eq!(value["already"], false, "conectó (no estaba): {raw}");
    assert_eq!(value["profile"], PERFIL_LOCAL, "perfil del fixture: {raw}");
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("ignored") && n.contains("not consumed")),
        "la nota indica la key ignorada (no consumida): {raw}"
    );
    assert_eq!(value["port"], port, "port: {raw}");

    client.cancel().await.expect("cancelar cliente");
}

/// `server_connect` a un host SIN enrolar y SIN key: error CLARO y
/// bilingüe que pide la privilege key — sin tocar la red (connect_count
/// queda en 0) y sin ningún valor de key en el mensaje.
#[tokio::test]
async fn tools_conn_live_servidor_nuevo_sin_key_pide_la_key() {
    if requisitos().is_none() {
        return;
    }
    let (manager, server) = servidor();
    let client = cliente_para(server).await;

    let llamada = llamar_blanda(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": "servidor-sin-enrolar.invalid",
            "port": 9987,
        })),
    )
    .await;
    println!("server_connect sin key (live): {}", llamada.raw);
    assert!(
        llamada.is_error,
        "sin key en un servidor nuevo debe fallar: {}",
        llamada.raw
    );
    let texto = format!("{} {}", llamada.raw, llamada.value);
    assert!(
        texto.contains("privilege key"),
        "el error pide la key: {texto}"
    );
    assert!(texto.contains("token_create"), "accionable: {texto}");
    assert!(texto.contains("Spanish"), "bilingüe: {texto}");
    assert!(
        !texto.contains("privilege_key"),
        "el error nunca ecoa el argumento con valores: {texto}"
    );
    // El fallo fue ANTES de tocar la red: nada se conectó ni se creó.
    assert_eq!(
        manager.connect_count(),
        0,
        "jamás se intentó conectar: {}",
        llamada.raw
    );
    assert!(
        !data_dir()
            .join("profiles")
            .join("srv-servidor-sin-enrolar-invalid")
            .exists(),
        "sin key no se crea perfil alguno"
    );

    client.cancel().await.expect("cancelar cliente");
}

/// Camino KEY FRESCA (enrol completo de un servidor NUEVO desde la tool):
/// SOLO con `BOT_EDICION_PRIVILEGE_KEY` en el entorno (se consume una vez).
/// Usa un data dir TEMPORAL propio para no ensuciar el data dir live del
/// fixture; el perfil `conn-fresh` queda en él y el TempDir lo borra todo.
#[tokio::test]
async fn tools_conn_live_key_fresca_enrol_completo() {
    if requisitos().is_none() {
        return;
    }
    if !hay_env(PRIVILEGE_KEY_ENV) {
        println!(
            "SKIP: {PRIVILEGE_KEY_ENV} no está definida: el camino KEY FRESCA consume la key \
             de un solo uso de un fixture recién reiniciado (scripts/ts-reset.sh); pásala con \
             `docker compose run --rm -e {PRIVILEGE_KEY_ENV}=… dev …`"
        );
        return;
    }
    let key = std::env::var(PRIVILEGE_KEY_ENV).expect("la env existe (hay_env)");
    let (host, port) = host_port_del_fixture();

    // Data dir TEMPORAL: el enrol de la tool escribe aquí, no en el live.
    let tmp = TempDir::nuevo("key-fresca");
    let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles (vacío)"));
    let server = BotServer::new(String::new(), Arc::clone(&manager));
    assert!(manager.current().is_none(), "arranca sin perfil actual");
    let client = cliente_para(server).await;

    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": host,
            "port": port,
            "privilege_key": key,
            "name": "conn-fresh",
        })),
    )
    .await;
    // D7 PRIMERO: el canario antes de imprimir nada (sin eco del contenido).
    assert!(
        !raw.contains(&key),
        "sin rastro de la key en la salida (D7)"
    );
    println!("server_connect key fresca (live):\n{raw}");
    assert_eq!(value["connected"], true, "salida: {raw}");
    assert_eq!(value["already"], false, "enrol nuevo: {raw}");
    assert_eq!(value["profile"], "conn-fresh", "perfil creado: {raw}");
    let otorgados = value["granted_groups"]
        .as_array()
        .expect("granted_groups presente en un enrol nuevo");
    assert!(
        !otorgados.is_empty(),
        "la key otorgó grupos (Server Admin): {raw}"
    );

    // Persistencia en el data dir TEMPORAL (el manager la sincronizó).
    let toml_path = tmp.ruta().join("profiles.toml");
    let toml = std::fs::read_to_string(&toml_path).expect("profiles.toml persistido");
    assert!(
        toml.contains("conn-fresh"),
        "el perfil quedó persistido: {toml}"
    );
    assert!(
        tmp.ruta()
            .join("profiles")
            .join("conn-fresh")
            .join("identity.age")
            .exists(),
        "identity.age del enrol presente"
    );
    assert_eq!(
        manager.current().as_deref(),
        Some("conn-fresh"),
        "la tool dejó el perfil como actual"
    );

    // Limpieza: el Drop del TempDir borra data dir, identidad y auditoría.
    client.cancel().await.expect("cancelar cliente");
    drop(manager);
    drop(tmp);
}

/// IDLE en vivo: manager con `with_idle_secs(2)` + `spawn_idle_watcher()`;
/// tras conectar y NO tocar nada, la desconexión por inactividad deja el
/// peek en `None` (≤ ~6 s) y la siguiente tool RECONECTA sola
/// (`connect_count` subió).
#[tokio::test]
async fn tools_conn_live_idle_desconecta_y_reconecta() {
    if requisitos().is_none() {
        return;
    }
    // Manager in-process PROPIO con idle de 2 s (sin tocar la env).
    let manager = Arc::new(
        ProfileManager::open(&data_dir())
            .expect("abrir profiles.toml")
            .with_idle_secs(2),
    );
    let watcher = manager.spawn_idle_watcher();
    let server = BotServer::new(PERFIL_LOCAL.to_owned(), Arc::clone(&manager));
    let client = cliente_para(server).await;

    // Conectar con UNA tool de lectura (el peek no conecta).
    let (_, raw) = llamar(&client, "server_info", None).await;
    println!("server_info inicial (live):\n{raw}");
    assert!(
        manager.current_if_connected().is_some(),
        "precondición: conexión viva"
    );
    assert_eq!(manager.connect_count(), 1, "primera conexión real");

    // NO tocar nada: esperar a que el watcher desconecte (peek → None).
    let inicio = tokio::time::Instant::now();
    loop {
        if manager.current_if_connected().is_none() {
            break;
        }
        assert!(
            inicio.elapsed() < IDLE_PLAZO,
            "el idle watcher no desconectó en {IDLE_PLAZO:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    println!("idle: desconectado tras {:?} (idle 2 s)", inicio.elapsed());

    // La siguiente tool RECONECTA sola.
    let (_, raw) = llamar(&client, "server_info", None).await;
    println!("server_info tras idle (live):\n{raw}");
    assert!(
        manager.current_if_connected().is_some(),
        "la tool reconectó sola tras el idle"
    );
    assert_eq!(
        manager.connect_count(),
        2,
        "la reconexión sube el contador (D8)"
    );

    // Higiene: abortar el watcher (el test termina igual, pero sin tarea viva).
    watcher.abort();
    client.cancel().await.expect("cancelar cliente");
}

/// RE-ENROL tras perder los grupos (0.3.1) — Caso A con key. Prepara un
/// perfil desechable enrolado con una key hacia un grupo de test, QUITA al
/// bot del grupo desde la conexión admin (el «server reset») y comprueba
/// las TRES formas del re-enrol:
///
/// 1. REUSE con conexión preparada (bot aún con el grupo base): la tool
///    detecta la pérdida (`access_lost` contra los grupos VIVOS), consume
///    la key y RE-ENROLA el MISMO perfil con la MISMA identidad;
/// 2. ALREADY con conexión viva (reconectado por una tool de lectura sin
///    el grupo de test): misma detección sobre el guard existente;
/// 3. REUSE con conexión IMPOSIBLE (guest puro, sin NINGÚN grupo: el
///    síntoma REAL del reset — 2568 en el `servergrouplist` de la unión
///    G2): la key re-enrola igual porque el core trabaja a nivel guest.
///
/// Tras cada re-enrol el grupo de test queda RESTAURADO, la identidad es
/// LA MISMA (export descifrado idéntico, mismo cldbid) y la nota del
/// output lo dice en EN/ES. La key jamás aparece en la salida (D7).
#[tokio::test]
async fn tools_conn_live_reenroll_con_key_tras_perder_grupos() {
    if requisitos().is_none() {
        return;
    }
    let (host, port) = host_port_del_fixture();
    let (_admin_manager, admin_server) = servidor();
    let admin = cliente_para(admin_server).await;
    let (gid, base_gid) = preparar_reenroll(&admin).await;
    let key1 = mint_key(&admin, gid).await;

    // Data dir TEMPORAL: el perfil desechable vive (y muere) aquí.
    let tmp = TempDir::nuevo("reenroll");
    let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles (vacío)"));
    let server = BotServer::new(String::new(), Arc::clone(&manager));
    let client = cliente_para(server).await;

    // ---- 0. ENROL del perfil desechable con la key #1 ----
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": host,
            "port": port,
            "privilege_key": key1,
            "name": PERFIL_REENROLL,
            "nickname_prefix": PREFIJO_REENROLL,
        })),
    )
    .await;
    // D7 PRIMERO: el canario antes de imprimir nada (sin eco del contenido).
    assert!(
        !raw.contains(&key1),
        "sin rastro de la key en la salida (D7)"
    );
    println!("server_connect enrol desechable (live):\n{raw}");
    assert_eq!(value["connected"], true, "enrol: {raw}");
    assert_eq!(value["profile"], PERFIL_REENROLL, "{raw}");
    let otorgados = value["granted_groups"]
        .as_array()
        .expect("un enrol nuevo trae granted_groups");
    assert!(
        otorgados
            .iter()
            .any(|g| g["id"].as_u64() == Some(gid as u64)),
        "la key otorgó el grupo de test: {raw}"
    );
    // La identidad del perfil, guardada para probar que el re-enrol la
    // CONSERVA (mismo export string descifrado).
    let master = std::env::var(MASTER_KEY_ENV).expect("requisitos ya validó la env");
    let identity_path = tmp
        .ruta()
        .join("profiles")
        .join(PERFIL_REENROLL)
        .join("identity.age");
    let export_antes = export_de(&identity_path, &master);

    // cldbid del bot desechable (G3 del status) para las ops del admin.
    let (status, _) = llamar(&client, "connection_status", None).await;
    let cldbid = status["editor_cldbid"].as_u64().expect("cldbid") as u32;
    assert!(tiene_grupo(&status, gid), "el bot tiene el grupo: {status}");
    dar_grupo_base(&admin, base_gid, cldbid).await;

    // ---- 1. camino REUSE con conexión preparada: quitar SÓLO el grupo de
    //         test (el bot conserva el base, que permite el servergrouplist
    //         de la unión G2) → detección + re-enrol ----
    let (value, raw) = llamar(&client, "server_disconnect", None).await;
    assert_eq!(value["disconnected"], true, "{raw}");
    quitar_grupos(&admin, &[gid], cldbid).await;
    let key2 = mint_key(&admin, gid).await;
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": host,
            "port": port,
            "privilege_key": key2,
        })),
    )
    .await;
    // D7 PRIMERO: el canario antes de imprimir nada (sin eco del contenido).
    assert!(
        !raw.contains(&key2),
        "sin rastro de la key en la salida (D7)"
    );
    println!("server_connect re-enrol reuse (live):\n{raw}");
    assert_eq!(value["connected"], true, "{raw}");
    assert_eq!(
        value["already"], false,
        "el re-enrol SÍ hizo trabajo: {raw}"
    );
    assert_eq!(value["profile"], PERFIL_REENROLL, "MISMO perfil: {raw}");
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("re-enroll")
                && n.contains("same identity")
                && n.contains("re-enrolar")
                && n.contains("misma identidad")),
        "nota del re-enrol bilingüe: {raw}"
    );
    let export_despues = export_de(&identity_path, &master);
    assert_eq!(
        export_antes, export_despues,
        "MISMA identidad: el export descifrado quedó intacto"
    );
    // El perfil persistido conserva SU prefijo (lo reescribió el core con
    // los datos del perfil, no con defaults).
    let toml = std::fs::read_to_string(tmp.ruta().join("profiles.toml")).expect("profiles.toml");
    assert!(
        toml.contains(&format!("nickname_prefix = \"{PREFIJO_REENROLL}\"")),
        "prefijo del perfil conservado: {toml}"
    );
    // El grupo quedó RESTAURADO en la conexión nueva (mismo cliente).
    let (status, raw) = llamar(&client, "connection_status", None).await;
    assert!(tiene_grupo(&status, gid), "grupo restaurado (reuse): {raw}");
    assert_eq!(
        status["editor_cldbid"].as_u64(),
        Some(cldbid as u64),
        "MISMO cliente (misma identidad): {raw}"
    );

    // ---- 2. camino ALREADY con pérdida: cerrar, quitar el grupo de NUEVO,
    //         reconectar (tool de lectura; el grupo base permite preparar
    //         el guard) y llamar server_connect CON key sobre la conexión
    //         viva ----
    let (value, raw) = llamar(&client, "server_disconnect", None).await;
    assert_eq!(value["disconnected"], true, "{raw}");
    quitar_grupos(&admin, &[gid], cldbid).await;
    let _ = llamar(&client, "server_info", None).await; // reconecta sin el grupo
    let (status, _) = llamar(&client, "connection_status", None).await;
    assert!(
        !tiene_grupo(&status, gid),
        "la reconexión ya NO tiene el grupo de test: {status}"
    );
    let key3 = mint_key(&admin, gid).await;
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port, "privilege_key": key3 })),
    )
    .await;
    // D7 PRIMERO: el canario antes de imprimir nada (sin eco del contenido).
    assert!(
        !raw.contains(&key3),
        "sin rastro de la key en la salida (D7)"
    );
    println!("server_connect re-enrol already (live):\n{raw}");
    assert_eq!(value["connected"], true, "{raw}");
    assert_eq!(
        value["already"], false,
        "ALREADY con pérdida + key → re-enrol (no idempotente): {raw}"
    );
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("re-enroll")),
        "nota del re-enrol (already): {raw}"
    );
    let (status, raw) = llamar(&client, "connection_status", None).await;
    assert!(
        tiene_grupo(&status, gid),
        "grupo restaurado (already): {raw}"
    );

    // ---- 3. el síntoma REAL del reset: guest PURO (sin NINGÚN grupo). La
    //         conexión con guard NI SIQUIERA se prepara (2568 en el
    //         servergrouplist de la unión G2) → la key re-enrola igual ----
    let (value, raw) = llamar(&client, "server_disconnect", None).await;
    assert_eq!(value["disconnected"], true, "{raw}");
    quitar_grupos(&admin, &[gid, base_gid], cldbid).await;
    let key4 = mint_key(&admin, gid).await;
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port, "privilege_key": key4 })),
    )
    .await;
    // D7 PRIMERO: el canario antes de imprimir nada (sin eco del contenido).
    assert!(
        !raw.contains(&key4),
        "sin rastro de la key en la salida (D7)"
    );
    println!("server_connect re-enrol con guest puro (live):\n{raw}");
    assert_eq!(
        value["connected"], true,
        "el re-enrol salva también la conexión imposible: {raw}"
    );
    assert_eq!(value["already"], false, "{raw}");
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("re-enroll") && n.contains("guarded connect failed")),
        "nota con el contexto del fallo de guard + re-enrol: {raw}"
    );
    let export_final = export_de(&identity_path, &master);
    assert_eq!(
        export_antes, export_final,
        "MISMA identidad en los tres re-enrols"
    );
    let (status, raw) = llamar(&client, "connection_status", None).await;
    assert!(
        tiene_grupo(&status, gid),
        "grupo restaurado (guest puro): {raw}"
    );

    // ---- Canario D7 sobre la AUDITORÍA REAL (M5, antes de soltar el
    //         TempDir): el audit.jsonl del perfil desechable NO contiene
    //         NINGUNA de las cuatro keys consumidas ----
    canario_audit_sin_keys(&tmp, &[&key1, &key2, &key3, &key4]);

    // ---- Limpieza completa ----
    limpiar_reenroll(client, manager, tmp, admin, &[gid, base_gid]).await;
}

/// RE-ENROL tras perder los grupos (0.3.1) — Caso B SIN key: NO es error;
/// el bot conecta (conserva el grupo base del arnés, que permite preparar
/// el guard) y la nota avisa de forma clara y accionable que hay que pedir
/// una privilege key NUEVA y repetir `server_connect`.
#[tokio::test]
async fn tools_conn_live_perdida_sin_key_avisa_key_nueva() {
    if requisitos().is_none() {
        return;
    }
    let (host, port) = host_port_del_fixture();
    let (_admin_manager, admin_server) = servidor();
    let admin = cliente_para(admin_server).await;
    let (gid, base_gid) = preparar_reenroll(&admin).await;
    let key1 = mint_key(&admin, gid).await;

    let tmp = TempDir::nuevo("perdida-sin-key");
    let manager = Arc::new(ProfileManager::open(tmp.ruta()).expect("abrir perfiles (vacío)"));
    let server = BotServer::new(String::new(), Arc::clone(&manager));
    let client = cliente_para(server).await;

    // ---- enrol del perfil desechable + «reset» (quitar el grupo de test;
    //         el bot conserva el grupo base del arnés) ----
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({
            "host": host,
            "port": port,
            "privilege_key": key1,
            "name": PERFIL_REENROLL,
            "nickname_prefix": PREFIJO_REENROLL,
        })),
    )
    .await;
    assert_eq!(value["connected"], true, "precondición enrol: {raw}");
    let (status, _) = llamar(&client, "connection_status", None).await;
    let cldbid = status["editor_cldbid"].as_u64().expect("cldbid") as u32;
    dar_grupo_base(&admin, base_gid, cldbid).await;
    let (value, raw) = llamar(&client, "server_disconnect", None).await;
    assert_eq!(value["disconnected"], true, "{raw}");
    quitar_grupos(&admin, &[gid], cldbid).await;

    // ---- server_connect SIN key: NO es error — conecta y la nota avisa
    //         que pida una key nueva ----
    let (value, raw) = llamar(
        &client,
        "server_connect",
        Some(serde_json::json!({ "host": host, "port": port })),
    )
    .await;
    println!("server_connect sin key tras pérdida (live):\n{raw}");
    assert_eq!(
        value["connected"], true,
        "conecta sin el grupo (no es error): {raw}"
    );
    assert_eq!(value["profile"], PERFIL_REENROLL, "{raw}");
    assert!(
        value["note"]
            .as_str()
            .is_some_and(|n| n.contains("lost its server groups")
                && n.contains("NEW single-use privilege key")
                && n.contains("server_connect")
                && n.contains("perdió sus grupos")
                && n.contains("privilege key nueva")),
        "nota bilingüe y accionable: {raw}"
    );
    // El grupo de test ya NO está entre los grupos vivos del editor.
    let (status, raw) = llamar(&client, "connection_status", None).await;
    assert_eq!(status["connected"], true, "conexión viva: {raw}");
    assert!(
        !tiene_grupo(&status, gid),
        "ya no tiene el grupo de test: {raw}"
    );

    // ---- Canario D7 sobre la AUDITORÍA REAL (antes de soltar el TempDir) ----
    canario_audit_sin_keys(&tmp, &[&key1]);

    // ---- Limpieza completa ----
    limpiar_reenroll(client, manager, tmp, admin, &[gid, base_gid]).await;
}
