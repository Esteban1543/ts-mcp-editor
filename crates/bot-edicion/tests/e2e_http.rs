//! Test E2E (FASE 7, punto 3 del plan): el flujo completo del producto contra
//! el servicio `bot-edicion` (imagen de release) por HTTP REAL — no in-process.
//!
//! Ejecución (desde la raíz del proyecto; el servicio debe estar ARRIBA):
//!
//! ```text
//! docker compose -f compose.dev.yaml build bot-edicion
//! docker compose -f compose.dev.yaml up -d bot-edicion
//! docker compose -f compose.dev.yaml run --rm dev \
//!   cargo test -p bot-edicion --features live -- --test-threads=1 e2e_http
//! ```
//!
//! Variables (todas opcionales):
//! * `BOT_EDICION_E2E_URL`: endpoint MCP (default `http://bot-edicion:8765/mcp`).
//!   Para la validación del SERVIDOR REAL se lanza otra instancia del servicio
//!   con `--profile principal` + `BOT_EDICION_TEST_MODE=1` y se apunta aquí
//!   (en ese modo los prefijos `[mcp-test]` son OBLIGATORIOS por G5; contra
//!   el fixture local son sólo higiene).
//! * `BOT_EDICION_E2E_TOKEN`: bearer token que el servicio exige (0.4.0: la
//!   key `Authorization: Bearer` es OBLIGATORIA — un servicio vivo la tiene
//!   siempre). Si falta, se usa `BOT_EDICION_HTTP_TOKEN` (la misma env del
//!   servicio). Sin ninguna de las dos NO se envía cabecera `Authorization`
//!   (útil sólo para el test de 401).
//! * `BOT_EDICION_E2E_PROFILE`: perfil esperado en `connection_status`
//!   (default `local`).
//! * `BOT_EDICION_E2E_HOST` + `BOT_EDICION_E2E_PORT` (opcionales): host:port
//!   del servidor TeaSpeak alcanzable POR EL SERVICIO e2e; con ellos corren
//!   el ciclo `server_connect`/`server_disconnect` y el flujo completo
//!   (0.3.0: `connection_status` YA NO conecta — el flujo necesita
//!   `server_connect` primero, así que sin ellos el flujo se SALTAN con un
//!   println).
//! * `BOT_EDICION_E2E_IDLE_SECS` (opcional): segundos de idle configurados
//!   EN EL SERVICIO (`BOT_EDICION_IDLE_SECS` del contenedor); con ella corre
//!   la prueba de desconexión por inactividad por HTTP (holgada, con
//!   margen).
//!
//! Modelo de ejecución: las destructivas EJECUTAN YA (sin tokens de
//! confirmación ni `plan_apply`): salida `DestructiveOutput` con
//! `executed=true` y pre-snapshot automático; `dry_run=true` sólo preview.
//! Todo lo que se crea lleva el prefijo `[mcp-test]`; al final se limpia y
//! se verifican escaneos frescos a cero.
#![cfg(feature = "live")]

use std::io::{Read as _, Write as _};
use std::net::TcpStream;
use std::time::Duration;

use serde_json::{Value, json};

const DEFAULT_URL: &str = "http://bot-edicion:8765/mcp";
const PREFIX: &str = "[mcp-test]";

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Cliente JSON-RPC mínimo sobre HTTP/1.1 (sin dependencias: el patrón de
/// http_auth/health). Una conexión TCP por petición (el servidor no mantiene
/// keep-alive). Envía `Authorization: Bearer` cuando recibe token (0.4.0: la
/// key es obligatoria) y `X-Forwarded-Proto: https` cuando se le pide
/// (modo sólo-HTTPS del servicio).
struct McpHttp {
    host: String,
    port: u16,
    path: String,
    token: Option<String>,
    forwarded_proto: Option<String>,
    session: Option<String>,
    next_id: u64,
}

struct HttpReply {
    status: u16,
    body: String,
}

impl McpHttp {
    fn from_url(url: &str, token: Option<String>) -> Self {
        let rest = url.strip_prefix("http://").unwrap_or(url);
        let (authority, path) = rest.split_once('/').unwrap_or((rest, "mcp"));
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.parse().unwrap_or(80)),
            None => (authority.to_string(), 80),
        };
        Self {
            host,
            port,
            path: format!("/{path}"),
            token,
            forwarded_proto: None,
            session: None,
            next_id: 1,
        }
    }

    /// Añade la cabecera `X-Forwarded-Proto` a las siguientes peticiones
    /// (0.4.0: sondeo contra un servicio en modo sólo-HTTPS).
    fn con_xfp(mut self, valor: &str) -> Self {
        self.forwarded_proto = Some(valor.to_owned());
        self
    }

    fn post(&mut self, body: &str) -> Result<HttpReply, String> {
        let mut stream = TcpStream::connect((self.host.as_str(), self.port))
            .map_err(|_| format!("connect {}:{}", self.host, self.port))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(120)))
            .map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
        let mut req = format!(
            "POST {} HTTP/1.1\r\nHost: {}:{}\r\n\
             Content-Type: application/json\r\nAccept: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n",
            self.path,
            self.host,
            self.port,
            body.len()
        );
        if let Some(token) = &self.token {
            req.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        if let Some(xfp) = &self.forwarded_proto {
            req.push_str(&format!("X-Forwarded-Proto: {xfp}\r\n"));
        }
        if let Some(session) = &self.session {
            req.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.write_all(body.as_bytes()))
            .map_err(|e| format!("write: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|e| format!("read: {e}"))?;
        let text = String::from_utf8_lossy(&raw).to_string();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("respuesta no HTTP: {}", &text[..text.len().min(80)]))?;
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_string())
            .unwrap_or_default();
        if let Some(sid) = text
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("mcp-session-id: "))
            .map(|l| l["Mcp-Session-Id:".len()..].trim().to_string())
            && !sid.is_empty()
        {
            self.session = Some(sid);
        }
        Ok(HttpReply { status, body })
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        let body = json!({"jsonrpc": "2.0", "method": method}).to_string();
        let reply = self.post(&body)?;
        if reply.status != 202 && reply.status != 200 {
            return Err(format!("notify {method} → HTTP {}", reply.status));
        }
        Ok(())
    }

    /// Llamada JSON-RPC; devuelve el campo `result` (o error con el mensaje
    /// del servidor / isError del tool).
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let body =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        let reply = self.post(&body)?;
        if reply.status != 200 {
            return Err(format!(
                "{method} → HTTP {} (body: {})",
                reply.status, reply.body
            ));
        }
        let parsed: Value =
            serde_json::from_str(&reply.body).map_err(|e| format!("JSON inválido: {e}"))?;
        if let Some(err) = parsed.get("error") {
            return Err(format!("{method} → error del protocolo: {err}"));
        }
        let result = parsed.get("result").cloned().ok_or("falta result")?;
        // Herramientas: isError=true lleva el motivo en content[0].text.
        if let Some(true) = result.get("isError").and_then(Value::as_bool) {
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("(sin texto)");
            return Err(format!("{method} → isError: {text}"));
        }
        Ok(result)
    }

    /// Llama una herramienta y devuelve su salida estructurada (o el texto
    /// parseado como JSON).
    fn tool(&mut self, name: &str, args: Value) -> Result<Value, String> {
        let result = self.call("tools/call", json!({"name": name, "arguments": args}))?;
        if let Some(sc) = result.get("structuredContent") {
            return Ok(sc.clone());
        }
        let text = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .ok_or("sin structuredContent ni text")?;
        serde_json::from_str(text).map_err(|e| format!("text no es JSON: {e}"))
    }
}

/// Espera a que el servicio conteste. 0.4.0: la key Bearer es OBLIGATORIA,
/// así que un cuerpo inválido (`{}`) SIN cabecera responde **401** (vivo,
/// con auth) y CON la key **400** (vivo, JSON inválido tras pasar la
/// auth). 200 también vale (petición válida).
fn wait_alive(url: &str) -> Result<(), String> {
    for _ in 0..30 {
        let mut probe = McpHttp::from_url(url, None);
        if let Ok(reply) = probe.post("{}") {
            if reply.status == 400 || reply.status == 401 || reply.status == 200 {
                return Ok(());
            }
            return Err(format!("el servicio contestó HTTP {}", reply.status));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    Err("el servicio bot-edicion no responde (¿está `up -d`?)".to_string())
}

fn setup() -> Option<(McpHttp, String)> {
    let url = env_or("BOT_EDICION_E2E_URL", DEFAULT_URL);
    // Token: `BOT_EDICION_E2E_TOKEN` o, si no, `BOT_EDICION_HTTP_TOKEN` (la
    // misma env del servicio). 0.4.0: un servicio vivo SIEMPRE exige key,
    // así que sin ninguna de las dos sólo funcionan los tests de 401.
    let mut token = env_or("BOT_EDICION_E2E_TOKEN", "");
    if token.trim().is_empty() {
        token = env_or("BOT_EDICION_HTTP_TOKEN", "");
    }
    let token = (!token.trim().is_empty()).then_some(token);
    if let Err(reason) = wait_alive(&url) {
        println!("SKIP: {reason} ({url})");
        return None;
    }
    let expected_profile = env_or("BOT_EDICION_E2E_PROFILE", "local");
    Some((McpHttp::from_url(&url, token), expected_profile))
}

/// (host, port) del servidor TeaSpeak alcanzable POR EL SERVICIO e2e, de
/// las envs `BOT_EDICION_E2E_HOST`/`BOT_EDICION_E2E_PORT`; `None` → SKIP
/// impreso (el orquestador las pasa cuando el servicio tiene un servidor
/// que alcanzar).
fn e2e_host_port() -> Option<(String, u16)> {
    let host = std::env::var("BOT_EDICION_E2E_HOST")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let port = std::env::var("BOT_EDICION_E2E_PORT")
        .ok()
        .filter(|v| !v.trim().is_empty());
    match (host, port) {
        (Some(host), Some(port)) => match port.trim().parse::<u16>() {
            Ok(p) => Some((host.trim().to_owned(), p)),
            Err(e) => {
                println!(
                    "SKIP: BOT_EDICION_E2E_PORT='{}' no es un puerto válido: {e}",
                    port.trim()
                );
                None
            }
        },
        _ => {
            println!(
                "SKIP: BOT_EDICION_E2E_HOST/BOT_EDICION_E2E_PORT ausentes: el orquestador \
                 las pasa para ejercitar server_connect contra el servidor del servicio e2e"
            );
            None
        }
    }
}

/// Encuentra un canal por nombre en `channel_list`.
fn find_channel<'a>(channels: &'a [Value], name: &str) -> Option<&'a Value> {
    channels
        .iter()
        .find(|c| c.get("name").and_then(Value::as_str) == Some(name))
}

fn channel_names(channels: &[Value]) -> Vec<String> {
    channels
        .iter()
        .filter_map(|c| c.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// 0.4.0: la key Bearer es OBLIGATORIA — sin cabecera → 401 seco; con la
/// key → initialize completo (200 + result). Si además
/// `BOT_EDICION_E2E_HTTPS_ONLY=true` (el orquestador la pasa cuando el
/// servicio corre en ese modo): sin `X-Forwarded-Proto` → 403 y con
/// `X-Forwarded-Proto: https` → 200 (este cliente corre DENTRO de la red
/// compose: su IP cae en el default de proxies de confianza).
#[test]
fn e2e_http_auth_obligatoria_y_https_only() {
    let url = env_or("BOT_EDICION_E2E_URL", DEFAULT_URL);
    if let Err(reason) = wait_alive(&url) {
        println!("SKIP: {reason} ({url})");
        return;
    }

    // 1) SIN Authorization → 401 (la key es obligatoria desde 0.4.0).
    let mut anon = McpHttp::from_url(&url, None);
    let reply = anon.post("{}").expect("POST sin auth");
    assert_eq!(reply.status, 401, "sin key debe ser 401: {}", reply.body);

    // Token: E2E o, si no, la misma env del servicio.
    let mut token = env_or("BOT_EDICION_E2E_TOKEN", "");
    if token.trim().is_empty() {
        token = env_or("BOT_EDICION_HTTP_TOKEN", "");
    }
    if token.trim().is_empty() {
        println!(
            "SKIP: sin BOT_EDICION_E2E_TOKEN ni BOT_EDICION_HTTP_TOKEN: \
             sólo se probó el 401"
        );
        return;
    }

    // 2) CON la key → initialize completo.
    let mut con_key = McpHttp::from_url(&url, Some(token.clone()));
    let init = con_key
        .call(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "e2e-http-auth", "version": "0.0.1"}
            }),
        )
        .expect("initialize con key");
    assert!(
        init.get("serverInfo").is_some(),
        "initialize con key debe responder serverInfo: {init}"
    );

    // 3) Modo sólo-HTTPS: sólo se ejercita si el orquestador lo declara.
    if env_or("BOT_EDICION_E2E_HTTPS_ONLY", "") != "true" {
        return;
    }
    let init_body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "e2e-http-auth-xfp", "version": "0.0.1"}
        }
    })
    .to_string();
    // Sin XFP → 403 aunque la key sea válida (nada se procesa).
    let mut sin_xfp = McpHttp::from_url(&url, Some(token.clone()));
    let reply = sin_xfp.post(&init_body).expect("POST sin XFP");
    assert_eq!(reply.status, 403, "sin XFP con https-only debe ser 403");
    // Con XFP: https → 200 (IP de la red compose = proxy de confianza).
    let mut con_xfp = McpHttp::from_url(&url, Some(token)).con_xfp("https");
    let reply = con_xfp.post(&init_body).expect("POST con XFP");
    assert_eq!(
        reply.status, 200,
        "con XFP https debe pasar: {}",
        reply.body
    );
}

#[test]
fn e2e_http_flujo_completo_del_producto() {
    let Some((mut mcp, expected_profile)) = setup() else {
        return;
    };
    // 0.3.0: `connection_status` YA NO conecta (peek) — el flujo necesita
    // `server_connect` primero, y para él hace falta el host:port del
    // servidor alcanzable POR EL SERVICIO (sin las envs → SKIP impreso).
    let Some((host, port)) = e2e_host_port() else {
        return;
    };

    // ---- 1. Handshake ----
    let init = mcp
        .call(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "e2e-http-test", "version": "0.0.1"}
            }),
        )
        .expect("initialize");
    let instructions = init
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        instructions.contains("snapshot") && instructions.to_lowercase().contains("español")
            || instructions.contains("spanish"),
        "instructions bilingües ausentes: {instructions}"
    );
    let server_name = init
        .pointer("/serverInfo/name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        server_name.contains("bot-edicion"),
        "serverInfo: {server_name}"
    );
    mcp.notify("notifications/initialized")
        .expect("initialized");

    // ---- 2. tools/list ----
    let tools = mcp.call("tools/list", json!({})).expect("tools/list");
    let names: Vec<String> = tools
        .get("tools")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    println!("[e2e] tools/list: {} herramientas", names.len());
    assert!(names.len() >= 35, "pocas herramientas: {}", names.len());
    for requerida in [
        "connection_status",
        "server_connect",
        "server_disconnect",
        "channel_create",
        "permissions_search",
        "snapshot_create",
        "probe_run",
        "template_apply",
    ] {
        assert!(
            names.iter().any(|n| n == requerida),
            "falta la tool {requerida}"
        );
    }

    // ---- 3. server_connect (0.3.0: conexión REAL antes del peek; camino
    // REUTILIZAR/ALREADY del perfil esperado — sin key: los perfiles
    // conocidos la ignoran) ----
    let connect = mcp
        .tool("server_connect", json!({"host": host, "port": port}))
        .expect("server_connect");
    println!(
        "[e2e] server_connect: profile={} already={}",
        connect
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        connect
            .get("already")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    assert_eq!(
        connect.get("connected").and_then(Value::as_bool),
        Some(true),
        "server_connect debe conectar: {connect}"
    );

    // ---- 3b. connection_status (peek sobre la conexión ya viva) ----
    let status = mcp
        .tool("connection_status", json!({}))
        .expect("connection_status");
    println!(
        "[e2e] connection_status: profile={} state={}",
        status.get("profile").and_then(Value::as_str).unwrap_or("?"),
        status.get("state").and_then(Value::as_str).unwrap_or("?")
    );
    assert_eq!(
        status.get("state").and_then(Value::as_str),
        Some("Connected")
    );
    assert_eq!(
        status.get("profile").and_then(Value::as_str),
        Some(expected_profile.as_str())
    );
    let editor_cldbid = status
        .get("editor_cldbid")
        .and_then(Value::as_u64)
        .expect("editor_cldbid");

    // ---- 4. permissions_search (catálogo en vivo en la imagen) ----
    let search = mcp
        .tool(
            "permissions_search",
            json!({"text": "music", "page_size": 10}),
        )
        .expect("permissions_search");
    let total = search.get("total").and_then(Value::as_u64).unwrap_or(0);
    println!("[e2e] permissions_search music: {total} resultados");
    assert!(total > 0, "catálogo vacío en la imagen");

    // ---- 4b. Pre-limpieza (idempotencia ante corridas fallidas previas) ----
    // (las destructivas EJECUTAN YA: sin plan ni token)
    let channels_now: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for canal in [format!("{PREFIX} e2e-ch"), format!("{PREFIX} e2e-r")] {
        if find_channel(&channels_now, &canal).is_some()
            && let Err(err) = mcp.tool("channel_delete", json!({"channel": canal}))
        {
            println!("[e2e] aviso: pre-clean del canal falló: {err}");
        }
    }
    if let Ok(groups_now) = mcp.tool("group_list", json!({"kind": "server"})) {
        let existe = groups_now
            .get("groups")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter().any(|g| {
                    g.get("name").and_then(Value::as_str)
                        == Some(format!("{PREFIX} e2e VIP").as_str())
                })
            })
            .unwrap_or(false);
        if existe
            && let Err(err) = mcp.tool(
                "group_delete",
                json!({"kind": "server", "group": format!("{PREFIX} e2e VIP"), "force": true}),
            )
        {
            println!("[e2e] aviso: pre-clean del grupo falló: {err}");
        }
    }

    // ---- 4c. Preparación del fixture: subir el límite de clones por IP del
    // grupo por defecto (los probes conectan desde la misma IP que el EDITOR;
    // tras un ts-reset el valor vuelve a 1 y el spawn muere con 521).
    // Solo para el fixture local (test_mode OFF; en el real lo bloquearía G5).
    if expected_profile == "local" {
        let info = mcp.tool("server_info", json!({})).expect("server_info");
        let guest_sgid = info
            .get("properties")
            .and_then(|p| p.get("virtualserver_default_servergroup"))
            .and_then(Value::as_str)
            .unwrap_or("11")
            .to_string();
        if let Err(err) = mcp.tool(
            "perm_set",
            json!({
                "target_type": "server_group",
                "group": guest_sgid,
                "perms": [{"name": "i_client_max_clones_ip", "value": 10}]
            }),
        ) {
            println!("[e2e] aviso: no se pudo subir el límite de clones: {err}");
        }
    }

    // ---- 5. Crear el rango [mcp-test] e2e VIP + permisos ----
    let group = mcp
        .tool(
            "group_create",
            json!({"kind": "server", "name": format!("{PREFIX} e2e VIP")}),
        )
        .expect("group_create");
    let sgid = group
        .get("id")
        .and_then(Value::as_u64)
        .expect("id del grupo") as u64;
    println!("[e2e] grupo VIP creado: sgid={sgid}");
    mcp.tool(
        "perm_set",
        json!({
            "target_type": "server_group",
            "group": sgid.to_string(),
            "perms": [
                {"name": "b_client_music_create_temporary", "value": 1},
                {"name": "b_channel_create_temporary", "value": 1},
                {"name": "i_channel_max_depth", "value": 2},
                {"name": "i_channel_join_power", "value": 30},
                {"name": "b_channel_join_permanent", "value": 1}
            ]
        }),
    )
    .expect("perm_set");
    let perms = mcp
        .tool(
            "perm_list",
            json!({"target_type": "server_group", "group": sgid.to_string()}),
        )
        .expect("perm_list");
    let perm_names: Vec<String> = perms
        .get("perms")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        perm_names.contains(&"b_client_music_create_temporary".to_string()),
        "el permiso exclusivo no se aplicó: {perm_names:?}"
    );
    println!(
        "[e2e] perm_list: {} permisos (incl. exclusivo TeaSpeak)",
        perm_names.len()
    );

    // ---- 5b. Regresión de compatibilidad: la forma LEGADO anidada ya NO se
    // publica en el inputSchema, pero el servidor debe seguir ACEPTÁNDOLA.
    // Exactamente dos llamadas legado: (a) `target` como OBJETO en perm_set,
    // (b) `target` como STRING con JSON dentro en perm_list.
    let legacy_obj = mcp
        .tool(
            "perm_set",
            json!({
                "target": {"server_group": {"group": sgid.to_string()}},
                "perms": [{"name": "i_channel_max_depth", "value": 2}]
            }),
        )
        .expect("perm_set legado (objeto)");
    assert_eq!(
        legacy_obj.get("applied").and_then(Value::as_u64),
        Some(1),
        "la forma legado (objeto) aplica la entrada: {legacy_obj}"
    );
    let target_json = serde_json::to_string(&json!({
        "server_group": {"group": sgid.to_string()}
    }))
    .expect("serializar el target legado");
    let legacy_str = mcp
        .tool("perm_list", json!({"target": target_json}))
        .expect("perm_list legado (string)");
    assert!(
        legacy_str
            .get("perms")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .any(|p| p.get("name").and_then(Value::as_str) == Some("i_channel_max_depth"))
            })
            .unwrap_or(false),
        "la forma legado (string) lee los mismos permisos: {legacy_str}"
    );
    println!("[e2e] legado: target objeto (perm_set) y string JSON (perm_list) aceptados");

    // ---- 6. Canal restringido + canal de la historia (ambos del ADMIN, para
    // que sobrevivan a la limpieza de la probe) + probe_run ----
    mcp.tool(
        "channel_create",
        json!({"name": format!("{PREFIX} e2e-ch"), "permanent": true, "max_clients": 8}),
    )
    .expect("channel_create e2e-ch");
    let restricted = mcp
        .tool(
            "channel_create",
            json!({"name": format!("{PREFIX} e2e-r"), "permanent": true,
                   "needed_talk_power": 25, "max_clients": 8}),
        )
        .expect("channel_create restringido");
    let restricted_path = restricted
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    println!("[e2e] canal restringido: {restricted_path}");
    let probe = mcp
        .tool(
            "probe_run",
            json!({
                "cases": [{
                    "name": "vip",
                    "as_server_groups": [sgid],
                    "actions": [
                        {"JoinChannel": {"path": restricted_path, "password": null}},
                        {"CreateChannel": {"name": format!("{PREFIX} e2e-probe-ch"), "parent": null, "permanent": false}}
                    ],
                    "expect": ["allowed", "allowed"]
                }],
                "lang": "en"
            }),
        )
        .expect("probe_run");
    let rendered = probe.get("rendered").and_then(Value::as_str).unwrap_or("");
    println!(
        "[e2e] probe tabla (1ª línea): {}",
        rendered.lines().next().unwrap_or("")
    );
    assert!(rendered.contains("PASS"), "la probe no pasó:\n{rendered}");

    // ---- 7. snapshot_create ----
    let snap = mcp
        .tool("snapshot_create", json!({}))
        .expect("snapshot_create");
    let snapshot_name = snap
        .get("snapshot")
        .and_then(Value::as_str)
        .expect("nombre")
        .to_string();
    println!("[e2e] snapshot: {snapshot_name}");

    // ---- 8. Borrado DIRECTO: ejecución inmediata con pre-snapshot ----
    let list_before: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let ch_path = find_channel(&list_before, &format!("{PREFIX} e2e-ch"))
        .and_then(|c| c.get("path"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let salida = mcp
        .tool("channel_delete", json!({"channel": ch_path}))
        .expect("channel_delete directo");
    assert_eq!(
        salida.get("executed").and_then(Value::as_bool),
        Some(true),
        "ejecución inmediata: {salida}"
    );
    assert_eq!(
        salida.pointer("/result/deleted").and_then(Value::as_bool),
        Some(true),
        "resultado del borrado: {salida}"
    );
    assert!(
        salida
            .get("auto_snapshot")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("auto-")),
        "pre-snapshot automático presente: {salida}"
    );
    let list_after: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        find_channel(&list_after, &format!("{PREFIX} e2e-ch")).is_none(),
        "tras el borrado directo el canal DEBE desaparecer"
    );
    println!("[e2e] borrado directo: ejecutado con pre-snapshot automático");

    // ---- 9. Restauración del snapshot ----
    let restore = mcp
        .tool("snapshot_restore", json!({"snapshot": snapshot_name}))
        .expect("snapshot_restore directo");
    assert_eq!(
        restore.get("executed").and_then(Value::as_bool),
        Some(true),
        "ejecución inmediata: {restore}"
    );
    assert!(
        restore.pointer("/result/failed").is_none_or(Value::is_null),
        "el restore aplicó sin fallos: {restore}"
    );
    let list_restored: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        find_channel(&list_restored, &format!("{PREFIX} e2e-ch")).is_some(),
        "el restore debe devolver el canal"
    );
    println!("[e2e] restore: canal devuelto");

    // ---- 10. G1: el canal por defecto es intocable ----
    let default_path = list_restored
        .iter()
        .find(|c| c.get("default_channel").and_then(Value::as_bool) == Some(true))
        .and_then(|c| c.get("path"))
        .and_then(Value::as_str)
        .expect("canal por defecto")
        .to_string();
    let g1_error = mcp
        .tool("channel_delete", json!({"channel": default_path}))
        .expect_err("G1 debe bloquear");
    assert!(g1_error.contains("G1"), "G1 no bloqueó: {g1_error}");
    let list_final: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        list_final
            .iter()
            .any(|c| c.get("default_channel").and_then(Value::as_bool) == Some(true)),
        "el canal por defecto sigue existiendo"
    );
    println!("[e2e] G1: borrado del canal por defecto bloqueado");

    // ---- 11. G2: Server Admin intocable (borrar Y membresías) ----
    let groups = mcp
        .tool("group_list", json!({"kind": "server"}))
        .expect("group_list");
    let admin_group = groups
        .get("groups")
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|g| {
                    let n = g.get("name").and_then(Value::as_str).unwrap_or("");
                    n.eq_ignore_ascii_case("Server Admin")
                })
                .and_then(|g| g.get("id"))
                .and_then(Value::as_u64)
        })
        .expect("grupo Server Admin");
    let g2_error = mcp
        .tool(
            "group_delete",
            json!({"kind": "server", "group": admin_group.to_string()}),
        )
        .expect_err("G2 debe bloquear");
    // Orden de guards documentado: G5 → G1 → G2. En modo test (validación del
    // servidor real) un grupo sin prefijo dispara G5 ANTES que G2; sin modo
    // test (local) dispara G2. Ambas son bloqueos correctos: se exige que la
    // operación esté bloqueada por una regla de protección y el grupo exista.
    assert!(
        g2_error.contains("G2") || g2_error.contains("G5"),
        "ni G2 ni G5 bloquearon: {g2_error}"
    );
    println!("[e2e] G2: borrado de Server Admin bloqueado");
    // G2 también guarda las MEMBRESÍAS del protegido: añadir un cliente al
    // grupo falla (en modo test el nombre/nickname puede disparar G5 antes).
    let g2_add_error = mcp
        .tool(
            "group_add_client",
            json!({"group": admin_group.to_string(), "client": editor_cldbid.to_string()}),
        )
        .expect_err("G2 debe bloquear group_add_client hacia Server Admin");
    assert!(
        g2_add_error.contains("G2") || g2_add_error.contains("G5"),
        "ni G2 ni G5 bloquearon group_add_client: {g2_add_error}"
    );
    println!("[e2e] G2: group_add_client hacia Server Admin bloqueado");

    // ---- 12. Limpieza total por las propias tools ----
    // (las destructivas ejecutan YA: llamada directa, sin plan ni token)
    for canal in [format!("{PREFIX} e2e-ch"), format!("{PREFIX} e2e-r")] {
        mcp.tool("channel_delete", json!({"channel": canal}))
            .expect("limpieza channel");
    }
    mcp.tool(
        "group_delete",
        json!({"kind": "server", "group": sgid.to_string(), "force": true}),
    )
    .expect("limpieza group");
    mcp.tool("probe_cleanup", json!({})).ok();
    let list_clean: Vec<Value> = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list")
        .get("channels")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let groups_clean: Vec<Value> = mcp
        .tool("group_list", json!({"kind": "server"}))
        .expect("group_list")
        .get("groups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let sobrantes_c: Vec<String> = channel_names(&list_clean)
        .into_iter()
        .filter(|n| n.starts_with(PREFIX))
        .collect();
    let sobrantes_g: Vec<String> = groups_clean
        .iter()
        .filter_map(|g| g.get("name").and_then(Value::as_str))
        .filter(|n| n.starts_with(PREFIX))
        .map(str::to_string)
        .collect();
    assert!(
        sobrantes_c.is_empty(),
        "canales [mcp-test] sobrantes: {sobrantes_c:?}"
    );
    assert!(
        sobrantes_g.is_empty(),
        "grupos [mcp-test] sobrantes: {sobrantes_g:?}"
    );
    println!("[e2e] limpieza: 0 restos de {PREFIX} (canales y grupos)");

    // Cierre de sesión (DELETE) es opcional; los escaneos frescos son la
    // prueba de estado limpio.
}

/// El `tools/list` por HTTP sirve los esquemas YA APLANADOS: las MISMAS
/// assertions que el lint unitario de `tools/schema.rs`, pero sobre lo que
/// sale POR EL CABLE — demuestra que el aplanador corre de verdad en el
/// camino servido, no sólo en el router en memoria.
///
/// * sin `$ref`/`$defs`/`$schema` en ningún nodo;
/// * ningún `type` array (`[T, "null"]` → `T`);
/// * cada propiedad con `description` no vacía Y (`type` | `enum` |
///   `oneOf` | `anyOf`);
/// * `oneOf`/`anyOf` SOLO dentro de `probe_run`.
#[test]
fn e2e_http_esquemas_servidos_sin_refs() {
    let Some((mut mcp, _)) = setup() else {
        return;
    };
    mcp.call(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "e2e-http-test", "version": "0.0.1"}
        }),
    )
    .expect("initialize");
    mcp.notify("notifications/initialized")
        .expect("initialized");

    // tools/list COMPLETO: respeta la paginación (`nextCursor`) por si el
    // servidor empezara a paginar — un lint parcial daría un pase silencioso.
    let mut tools: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = json!({});
        if let Some(c) = &cursor {
            params["cursor"] = json!(c);
        }
        let page = mcp.call("tools/list", params).expect("tools/list");
        tools.extend(
            page.get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        tools.len(),
        40,
        "el nº de tools cambió: actualiza este lint (y el de tools/schema.rs)"
    );

    for tool in &tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("(sin nombre)");
        let schema = tool
            .get("inputSchema")
            .expect("cada tool publica inputSchema");
        let serializado = serde_json::to_string(schema).expect("schema serializable");
        for prohibida in ["$ref", "$defs", "$schema"] {
            assert!(
                !serializado.contains(prohibida),
                "tool `{name}`: contiene `{prohibida}`:\n{serializado}"
            );
        }

        walk_schema(schema, &mut |nodo| {
            // Ningún `type` puede ser array tras el aplanado.
            if let Some(tipo) = nodo.get("type") {
                assert!(!tipo.is_array(), "tool `{name}`: `type` es array: {tipo}");
            }
            // `oneOf`/`anyOf` sólo dentro de probe_run.
            for combo in ["oneOf", "anyOf"] {
                if nodo.contains_key(combo) {
                    assert_eq!(
                        name, "probe_run",
                        "tool `{name}`: `{combo}` sólo está permitido en probe_run"
                    );
                }
            }
            // Cada propiedad: description no vacía Y (type | enum | oneOf |
            // anyOf). Las claves PascalCase son el TAG de una variante de
            // enum externamente etiquetado (acciones de probe_run): se saltan.
            if let Some(Value::Object(props)) = nodo.get("properties") {
                for (prop, esquema) in props {
                    let e = esquema.as_object().expect("propiedad objeto");
                    if prop.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                        continue;
                    }
                    let descripcion = e.get("description").and_then(Value::as_str).unwrap_or("");
                    assert!(
                        !descripcion.trim().is_empty(),
                        "tool `{name}`: propiedad `{prop}` sin description"
                    );
                    assert!(
                        e.contains_key("type")
                            || e.contains_key("enum")
                            || e.contains_key("oneOf")
                            || e.contains_key("anyOf"),
                        "tool `{name}`: propiedad `{prop}` sin type/enum/oneOf/anyOf: {e:?}"
                    );
                }
            }
        });
    }
    println!(
        "[e2e] lint de esquemas servidos: {} tools planas, sin $ref/$defs/$schema",
        tools.len()
    );
}

/// Ciclo de CONEXIÓN por HTTP (0.3.0, ola 3) contra el servicio real:
/// `server_connect` al host:port del servicio (camino REUTILIZAR/ALREADY
/// del perfil esperado) → `server_disconnect` → `connection_status`
/// `connected:false` con la nota → una tool de lectura RECONECTA sola.
/// Sin `BOT_EDICION_E2E_HOST`/`BOT_EDICION_E2E_PORT` el test se SALTAN con
/// un println. El camino de key fresca NO se prueba aquí (crearía un admin
/// real en el servidor del dueño).
#[test]
fn e2e_http_ciclo_server_connect_disconnect_y_reconexion() {
    let Some((mut mcp, expected_profile)) = setup() else {
        return;
    };
    let Some((host, port)) = e2e_host_port() else {
        return;
    };
    mcp.call(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "e2e-http-test", "version": "0.0.1"}
        }),
    )
    .expect("initialize");
    mcp.notify("notifications/initialized")
        .expect("initialized");

    // ---- server_connect: conocido (el perfil del servicio casa host:port)
    // o ya conectado (ALREADY); en ambos `connected:true` y el perfil
    // esperado. Sin key: los perfiles conocidos la ignoran.
    let connect = mcp
        .tool("server_connect", json!({"host": host, "port": port}))
        .expect("server_connect");
    println!(
        "[e2e] server_connect: profile={} already={}",
        connect
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or("?"),
        connect
            .get("already")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    );
    assert_eq!(
        connect.get("connected").and_then(Value::as_bool),
        Some(true),
        "server_connect debe conectar: {connect}"
    );
    assert_eq!(
        connect.get("profile").and_then(Value::as_str),
        Some(expected_profile.as_str()),
        "el perfil esperado reutiliza su identidad: {connect}"
    );

    // ---- server_disconnect: la conexión queda CERRADA ----
    let disc = mcp
        .tool("server_disconnect", json!({}))
        .expect("server_disconnect");
    println!(
        "[e2e] server_disconnect: profile={}",
        disc.get("profile").and_then(Value::as_str).unwrap_or("?")
    );
    assert_eq!(
        disc.get("disconnected").and_then(Value::as_bool),
        Some(true),
        "había conexión y se cerró: {disc}"
    );

    // ---- connection_status SIN conexión: peek con la nota ----
    let status = mcp
        .tool("connection_status", json!({}))
        .expect("connection_status");
    assert_eq!(
        status.get("connected").and_then(Value::as_bool),
        Some(false),
        "peek desconectado: {status}"
    );
    let note = status.get("note").and_then(Value::as_str).unwrap_or("");
    assert!(
        note.contains("server_connect"),
        "la nota guía hacia server_connect: {note}"
    );

    // ---- UNA tool de lectura: RECONEXIÓN automática ----
    let list = mcp
        .tool("channel_list", json!({}))
        .expect("channel_list (reconecta sola)");
    assert!(
        list.get("channels").and_then(Value::as_array).is_some(),
        "la tool reconectó y respondió: {list}"
    );
    println!("[e2e] ciclo de conexión: connect → disconnect → status → reconexión OK");

    // Dejar el servicio CONECTADO como lo encontró (las pruebas siguientes
    // del mismo binario cuentan con una conexión sana; ver flujo completo).
    mcp.tool("server_connect", json!({"host": host, "port": port}))
        .expect("server_connect final (reconectar)");
}

/// Desconexión por INACTIVIDAD por HTTP (0.3.0, ola 3): el SERVICIO corre
/// con su propia `BOT_EDICION_IDLE_SECS`; la env del TEST dice cuántos
/// segundos son para esperar el margen. SOLO con
/// `BOT_EDICION_IDLE_SECS` del servicio reflejada en
/// `BOT_EDICION_E2E_IDLE_SECS` (sin ella → SKIP con println): server_connect,
/// esperar idle + margen holgado SIN actividad, `connection_status` →
/// `connected:false`.
#[test]
fn e2e_http_idle_desconecta_por_inactividad() {
    let Some(raw_secs) = std::env::var("BOT_EDICION_E2E_IDLE_SECS")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        println!(
            "SKIP: BOT_EDICION_E2E_IDLE_SECS ausente: pasa los segundos de idle configurados \
             EN EL SERVICIO (BOT_EDICION_IDLE_SECS del contenedor e2e)"
        );
        return;
    };
    let Ok(idle_secs) = raw_secs.trim().parse::<u64>() else {
        println!("SKIP: BOT_EDICION_E2E_IDLE_SECS='{raw_secs}' no es un número de segundos");
        return;
    };
    if idle_secs == 0 {
        println!("SKIP: idle_secs=0 desactiva la desconexión por inactividad en el servicio");
        return;
    }
    let Some((mut mcp, _)) = setup() else {
        return;
    };
    let Some((host, port)) = e2e_host_port() else {
        return;
    };
    mcp.call(
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "e2e-http-test", "version": "0.0.1"}
        }),
    )
    .expect("initialize");
    mcp.notify("notifications/initialized")
        .expect("initialized");

    // Garantizar una conexión viva AL EMPEZAR la ventana (ALREADY o REUSE).
    let connect = mcp
        .tool("server_connect", json!({"host": host, "port": port}))
        .expect("server_connect");
    assert_eq!(
        connect.get("connected").and_then(Value::as_bool),
        Some(true),
        "precondición: conexión viva: {connect}"
    );

    // NO tocar nada durante idle + margen holgado (6 s: arranque del
    // watcher, latencia del fixture y el re-chequeo del bucle).
    let espera = Duration::from_secs(idle_secs.saturating_add(6));
    println!("[e2e] idle: esperando {espera:?} sin actividad…");
    std::thread::sleep(espera);

    let status = mcp
        .tool("connection_status", json!({}))
        .expect("connection_status");
    assert_eq!(
        status.get("connected").and_then(Value::as_bool),
        Some(false),
        "el idle del servicio debió desconectar: {status}"
    );
    println!("[e2e] idle: la desconexión por inactividad llegó por HTTP");
}

/// Visita TODO nodo-objeto del árbol del esquema (réplica del helper del
/// lint unitario en `tools/schema.rs`).
fn walk_schema(value: &Value, visit: &mut dyn FnMut(&serde_json::Map<String, Value>)) {
    match value {
        Value::Object(map) => {
            visit(map);
            for hijo in map.values() {
                walk_schema(hijo, visit);
            }
        }
        Value::Array(items) => {
            for item in items {
                walk_schema(item, visit);
            }
        }
        _ => {}
    }
}
