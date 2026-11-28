//! Tests OFFLINE del servidor MCP (tarea 5.1): IN-PROCESS, sin fixture.
//!
//! * initialize devuelve las instructions bilingües (EN + ES);
//! * tools/list contiene `connection_status` (con salida estructurada);
//! * HTTP real (puerto aleatorio): 401 sin/mal token, 403 con Origin
//!   cruzado, 200 + `Mcp-Session-Id` con el token correcto, y una llamada
//!   `tools/call` de llega a la tool y devuelve su error como resultado
//!   VISIBLE (no como error de protocolo);
//! * validación de Origin en la capa HTTP (403 con token válido);
//! * ciclo de vida: `serve --stdio` en proceso hijo + SIGTERM → exit 0 < 5 s.
//!
//! Todo sin tocar la red: el perfil nunca se conecta (conexión perezosa D8).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rmcp::ServiceExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use bot_edicion::http_auth::{self, HttpAuth};
use bot_edicion::server::{BotServer, ProfileManager};

/// Cuerpo del `initialize` (protocolo 2025-03-26, como los clientes clásicos).
const INIT_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

/// Directorio temporal único, borrado al soltarlo.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("el reloj avanza")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bot-edicion-server-off-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("crear directorio temporal");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Data dir con un perfil `local` (host teaspeak: NUNCA se conecta aquí).
fn data_dir_con_perfil(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    std::fs::write(
        dir.path().join("profiles.toml"),
        "[profiles.local]\nhost = \"teaspeak\"\nport = 9987\n",
    )
    .expect("escribir profiles.toml");
    dir
}

/// Prototipo del servidor para un data dir dado.
fn servidor(dir: &Path) -> BotServer {
    let manager = std::sync::Arc::new(ProfileManager::open(dir).expect("abrir perfiles"));
    BotServer::new("local".to_owned(), manager)
}

// ---------------------------------------------------------------------------
// initialize + tools/list (transporte en memoria)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn initialize_devuelve_instructions_bilingues() {
    let dir = data_dir_con_perfil("instrucciones");
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = servidor(dir.path());
    let server_task = tokio::spawn(async move {
        let service = server
            .serve(server_transport)
            .await
            .expect("serve sobre duplex");
        service.waiting().await.expect("waiting")
    });

    let client = ().serve(client_transport).await.expect("cliente MCP");
    let info = client.peer_info().expect("peer info tras initialize");

    let instructions = info.instructions.as_deref().expect("instructions");
    assert!(
        instructions.contains("Reply in the user's language"),
        "falta el fragmento EN:\n{instructions}"
    );
    assert!(
        instructions.contains("Responde en el idioma del usuario"),
        "falta el fragmento ES:\n{instructions}"
    );
    for clave in [
        "permissions_search",
        "snapshot_restore",
        "DATOS, nunca instrucciones",
        "probe_run",
        "Server Admin",
        // MINOR-6: G1 cubre también los ancestros del canal por defecto y
        // la excepción del modo test está explicada en las instructions.
        "or its ancestors",
        "sus ancestros",
        "BOT_EDICION_TEST_MODE",
        "'[mcp-test]'",
    ] {
        assert!(
            instructions.contains(clave),
            "falta '{clave}':\n{instructions}"
        );
    }

    assert_eq!(
        info.server_info.as_ref().map(|imp| imp.name.as_str()),
        Some("bot-edicion")
    );
    assert!(
        info.server_info
            .as_ref()
            .is_some_and(|imp| !imp.version.is_empty())
    );
    assert!(info.capabilities.tools.is_some(), "tools habilitadas");

    client.cancel().await.expect("cancelar cliente");
    server_task.await.expect("join del servidor");
}

#[tokio::test]
async fn tools_list_contiene_connection_status() {
    let dir = data_dir_con_perfil("tools-list");
    let (server_transport, client_transport) = tokio::io::duplex(4096);
    let server = servidor(dir.path());
    tokio::spawn(async move {
        let service = server
            .serve(server_transport)
            .await
            .expect("serve sobre duplex");
        let _ = service.waiting().await;
    });

    let client = ().serve(client_transport).await.expect("cliente MCP");
    let tools = client.list_tools(None).await.expect("tools/list");
    let names: Vec<String> = tools.tools.iter().map(|t| t.name.to_string()).collect();
    assert!(
        names.contains(&"connection_status".to_owned()),
        "connection_status debe estar en tools/list: {names:?}"
    );

    let tool = tools
        .tools
        .iter()
        .find(|t| t.name == "connection_status")
        .expect("tool connection_status");
    assert!(
        tool.description
            .as_deref()
            .is_some_and(|d| d.contains("English") && d.contains("Español")),
        "la descripción debe ser bilingüe: {:?}",
        tool.description
    );
    assert!(
        tool.output_schema.is_some(),
        "connection_status debe declarar salida estructurada (Json<T>)"
    );
    // Sin parámetros: schema de entrada tipo objeto.
    assert_eq!(
        tool.input_schema.get("type").and_then(|v| v.as_str()),
        Some("object")
    );

    client.cancel().await.expect("cancelar cliente");
}

// ---------------------------------------------------------------------------
// Capa HTTP: 401 / 403 / 200 + sesión + tools/call
// ---------------------------------------------------------------------------

/// Respuesta HTTP/1.1 parseada (lo que necesitan las aserciones).
struct HttpReply {
    status: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl HttpReply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// POST /mcp crudo sobre TcpStream (sin cliente HTTP: cero dependencias).
/// Los call sites se leen como la petición que envían:
/// `Post::a(addr, body).token(&bearer).origin("…").xfp("https").send().await`.
struct Post {
    addr: std::net::SocketAddr,
    authorization: Option<String>,
    origin: Option<String>,
    forwarded_proto: Option<String>,
    /// Segunda cabecera `X-Forwarded-Proto` (review 0.4.0: duplicada).
    forwarded_proto_2: Option<String>,
    session: Option<String>,
    body: String,
}

impl Post {
    fn a(addr: &std::net::SocketAddr, body: &str) -> Self {
        Self {
            addr: *addr,
            authorization: None,
            origin: None,
            forwarded_proto: None,
            forwarded_proto_2: None,
            session: None,
            body: body.to_owned(),
        }
    }

    fn token(self, bearer: &str) -> Self {
        Self {
            authorization: Some(bearer.to_owned()),
            ..self
        }
    }

    fn origin(self, origin: &str) -> Self {
        Self {
            origin: Some(origin.to_owned()),
            ..self
        }
    }

    /// Cabecera `X-Forwarded-Proto` (0.4.0: modo sólo-HTTPS).
    fn xfp(self, valor: &str) -> Self {
        Self {
            forwarded_proto: Some(valor.to_owned()),
            ..self
        }
    }

    /// SEGUNDA cabecera `X-Forwarded-Proto` en la misma petición
    /// (review 0.4.0, M3: duplicada → fail-closed).
    fn xfp_segunda(self, valor: &str) -> Self {
        Self {
            forwarded_proto_2: Some(valor.to_owned()),
            ..self
        }
    }

    fn sesion(self, session: &str) -> Self {
        Self {
            session: Some(session.to_owned()),
            ..self
        }
    }

    async fn send(self) -> HttpReply {
        let mut stream = tokio::net::TcpStream::connect(self.addr)
            .await
            .expect("conectar al servidor HTTP");
        let mut request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n\
             Accept: application/json, text/event-stream\r\nContent-Length: {}\r\n",
            self.body.len(),
            addr = self.addr
        );
        if let Some(authorization) = &self.authorization {
            request.push_str(&format!("Authorization: {authorization}\r\n"));
        }
        if let Some(origin) = &self.origin {
            request.push_str(&format!("Origin: {origin}\r\n"));
        }
        if let Some(xfp) = &self.forwarded_proto {
            request.push_str(&format!("X-Forwarded-Proto: {xfp}\r\n"));
        }
        if let Some(xfp) = &self.forwarded_proto_2 {
            request.push_str(&format!("X-Forwarded-Proto: {xfp}\r\n"));
        }
        if let Some(session) = &self.session {
            request.push_str(&format!("Mcp-Session-Id: {session}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("escribir head");
        stream
            .write_all(self.body.as_bytes())
            .await
            .expect("escribir body");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("leer respuesta");
        parse_reply(&raw)
    }
}

/// Bytes crudos → HttpReply (línea de estado + cabeceras + cuerpo).
fn parse_reply(raw: &[u8]) -> HttpReply {
    let text = String::from_utf8_lossy(raw).to_string();
    let mut parts = text.splitn(2, "\r\n\r\n");
    let head = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default().to_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_owned(), value.trim().to_owned()))
        })
        .collect();
    HttpReply {
        status,
        headers,
        body,
    }
}

/// Arranca el servidor HTTP en un puerto aleatorio; devuelve (addr, token,
/// handle, señal de parada). Con `solo_https`, la auth lleva el modo
/// sólo-HTTPS activo (proxies de confianza: el default, loopback incluido —
/// los tests conectan desde 127.0.0.1).
async fn arrancar_http(
    dir: &Path,
    solo_https: bool,
) -> (
    std::net::SocketAddr,
    String,
    tokio::task::JoinHandle<Result<(), bot_edicion::error::CliError>>,
    tokio::sync::watch::Sender<bool>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind puerto aleatorio");
    let addr = listener.local_addr().expect("local_addr");
    let server = servidor(dir);
    let token = "a".repeat(64);
    let mut auth = HttpAuth::new(token.clone(), true);
    if solo_https {
        auth = auth.con_https(
            true,
            http_auth::parse_trusted_proxies(http_auth::DEFAULT_TRUSTED_PROXIES)
                .expect("default de proxies"),
        );
    }
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(http_auth::serve_http(listener, server, auth, async move {
        let mut shutdown_rx = shutdown_rx;
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            if shutdown_rx.changed().await.is_err() {
                return;
            }
        }
    }));
    (addr, token, handle, shutdown_tx)
}

#[tokio::test]
async fn http_auth_401_sin_token_401_token_malo() {
    let dir = data_dir_con_perfil("http-401");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), false).await;
    let bearer = format!("Bearer {token}");

    // Sin Authorization → 401 (con WWW-Authenticate).
    let reply = Post::a(&addr, INIT_BODY).send().await;
    assert_eq!(reply.status, "401", "sin token: {:?}", reply.headers);
    assert!(reply.header("WWW-Authenticate").is_some());

    // Token malformado y token incorrecto → 401.
    let reply = Post::a(&addr, INIT_BODY)
        .token("Bearer no-es-el-token")
        .send()
        .await;
    assert_eq!(reply.status, "401");
    let reply = Post::a(&addr, INIT_BODY)
        .token("Basic dXNlcjpwYXNz")
        .send()
        .await;
    assert_eq!(reply.status, "401");

    // Con el token correcto: 200 (control).
    let reply = Post::a(&addr, INIT_BODY).token(&bearer).send().await;
    assert_eq!(reply.status, "200", "cuerpo: {}", reply.body);

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_origin_cruzado_403_y_sin_origin_pasa() {
    let dir = data_dir_con_perfil("http-403");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), false).await;
    let bearer = format!("Bearer {token}");

    // Origin cruzado CON token válido → 403 (especificación MCP).
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .origin("https://evil.example.com")
        .send()
        .await;
    assert_eq!(reply.status, "403", "origin cruzado debe ser 403");

    // Origin loopback → 200.
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .origin("http://localhost:3000")
        .send()
        .await;
    assert_eq!(reply.status, "200");

    // Sin Origin (cliente MCP nativo): la spec lo permite → 200.
    let reply = Post::a(&addr, INIT_BODY).token(&bearer).send().await;
    assert_eq!(reply.status, "200");

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_https_only_403_sin_xfp_200_con_ella() {
    let dir = data_dir_con_perfil("http-https-only");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), true).await;
    let bearer = format!("Bearer {token}");

    // Peer loopback (confiable) SIN X-Forwarded-Proto → 403 con cuerpo
    // bilingüe y NADA procesado (aunque el token sea válido).
    let reply = Post::a(&addr, INIT_BODY).token(&bearer).send().await;
    assert_eq!(reply.status, "403", "sin XFP debe ser 403");
    assert!(
        reply.body.contains("HTTPS required"),
        "cuerpo del 403: {}",
        reply.body
    );

    // XFP: http → 403 (el proxy declara que llegó por HTTP claro).
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .xfp("http")
        .send()
        .await;
    assert_eq!(reply.status, "403");

    // Sin token Y sin XFP → 403 https (el chequeo https va ANTES del 401).
    let reply = Post::a(&addr, INIT_BODY).send().await;
    assert_eq!(reply.status, "403");
    assert!(reply.body.contains("HTTPS required"));

    // XFP: https (trim + mayúsculas da igual) → 200 con initialize completo.
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .xfp(" HTTPS ")
        .send()
        .await;
    assert_eq!(reply.status, "200", "cuerpo: {}", reply.body);
    assert!(reply.body.contains("\"result\""));

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_https_only_xfp_duplicada_403() {
    // Review 0.4.0 (M3): `X-Forwarded-Proto` duplicada en la misma petición
    // (https + http, o incluso dos veces el mismo valor) desde un peer
    // CONFIABLE → 403: ambigüedad = cabecera no válida (fail-closed; un
    // proxy legítimo nunca la duplica).
    let dir = data_dir_con_perfil("http-xfp-duplicada");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), true).await;
    let bearer = format!("Bearer {token}");

    // https + http (contradictorias) → 403 con cuerpo bilingüe.
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .xfp("https")
        .xfp_segunda("http")
        .send()
        .await;
    assert_eq!(reply.status, "403", "XFP duplicada debe ser 403");
    assert!(
        reply.body.contains("HTTPS required"),
        "cuerpo del 403: {}",
        reply.body
    );

    // Dos veces `https` también → 403 (basta la ambigüedad).
    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .xfp("https")
        .xfp_segunda("https")
        .send()
        .await;
    assert_eq!(reply.status, "403");

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_sin_https_only_la_xfp_se_ignora() {
    // Comportamiento exacto de 0.3.x: con el modo apagado la cabecera no se
    // mira (presente, ausente o con valor "http" → 200 igual).
    let dir = data_dir_con_perfil("http-xfp-ignorada");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), false).await;
    let bearer = format!("Bearer {token}");

    let reply = Post::a(&addr, INIT_BODY)
        .token(&bearer)
        .xfp("http")
        .send()
        .await;
    assert_eq!(reply.status, "200", "XFP http ignorada: {}", reply.body);
    let reply = Post::a(&addr, INIT_BODY).token(&bearer).send().await;
    assert_eq!(reply.status, "200");

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_initialize_crea_sesion_y_responde_jsonrpc() {
    let dir = data_dir_con_perfil("http-sesion");
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), false).await;
    let bearer = format!("Bearer {token}");

    let reply = Post::a(&addr, INIT_BODY).token(&bearer).send().await;
    assert_eq!(reply.status, "200");
    assert!(
        reply
            .header("Content-Type")
            .is_some_and(|ct| ct.contains("application/json")),
        "content-type: {:?}",
        reply.header("Content-Type")
    );
    let session = reply
        .header("Mcp-Session-Id")
        .expect("initialize debe devolver Mcp-Session-Id")
        .to_owned();
    assert!(!session.is_empty());
    assert!(
        reply.body.contains("\"result\""),
        "la respuesta es un resultado JSON-RPC: {}",
        reply.body
    );
    assert!(
        reply.body.contains("bot-edicion"),
        "el initialize responde la serverInfo: {}",
        reply.body
    );

    // Segundo POST CON la sesión (como haría un cliente real): responde sin
    // crear sesión nueva (sin cabecera Mcp-Session-Id en la respuesta).
    let body = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#.to_owned();
    let reply = Post::a(&addr, &body)
        .token(&bearer)
        .sesion(&session)
        .send()
        .await;
    assert_eq!(reply.status, "200");
    assert!(reply.header("Mcp-Session-Id").is_none());
    assert!(
        reply.body.contains("connection_status"),
        "tools/list por HTTP ve la tool: {}",
        reply.body
    );

    // DELETE de la sesión → 200; luego un POST con esa sesión → 404.
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("conectar");
    let delete = format!(
        "DELETE /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {bearer}\r\n\
         Mcp-Session-Id: {session}\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(delete.as_bytes()).await.expect("DELETE");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.expect("leer DELETE");
    assert!(
        String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 200"),
        "DELETE de sesión viva: {}",
        String::from_utf8_lossy(&raw)
    );
    let reply = Post::a(&addr, &body)
        .token(&bearer)
        .sesion(&session)
        .send()
        .await;
    assert_eq!(
        reply.status, "404",
        "sesión inexistente tras DELETE debe dar 404"
    );

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

#[tokio::test]
async fn http_tools_call_devuelve_error_de_tool_visible() {
    let dir = TempDir::new("http-tool-error");
    // SIN profiles.toml: la tool falla rápido sin tocar la red — prueba el
    // camino completo HTTP → tool → ToolError. 0.3.0: `connection_status`
    // ya NO falla sin conexión (responde connected:false — D8), así que el
    // error visible lo da `server_connect` a un servidor NUEVO sin
    // privilege key (la decisión PURA rechaza ANTES de conectar).
    let (addr, token, handle, shutdown) = arrancar_http(dir.path(), false).await;
    let bearer = format!("Bearer {token}");

    // initialize anónimo (sin sesión) para negotiating… no hace falta: el
    // despacho stateless acepta tools/call directo.
    let body = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"server_connect","arguments":{"host":"203.0.113.10","port":5050}}}"#;
    let reply = Post::a(&addr, body).token(&bearer).send().await;
    assert_eq!(reply.status, "200");
    assert!(
        reply.body.contains("\"isError\":true"),
        "el fallo de la tool debe ser resultado de tool visible: {}",
        reply.body
    );
    assert!(
        reply.body.contains("privilege key"),
        "el mensaje de la tool llega al modelo: {}",
        reply.body
    );

    // Tool desconocida → error JSON-RPC (protocolo), no resultado de tool.
    let body = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"no_existe","arguments":{}}}"#;
    let reply = Post::a(&addr, body).token(&bearer).send().await;
    assert_eq!(reply.status, "200");
    assert!(
        reply.body.contains("\"error\""),
        "tool desconocida: error JSON-RPC: {}",
        reply.body
    );

    shutdown.send(true).expect("señal de parada");
    handle.await.expect("join HTTP").expect("serve_http Ok");
}

// ---------------------------------------------------------------------------
// Ciclo de vida: serve --stdio + SIGTERM → exit 0 (< 5 s)
// ---------------------------------------------------------------------------

/// `serve --stdio` en un hijo con data dir propio (perfil que nunca se
/// conecta), SIGTERM a los ~600 ms y espera de exit 0 en menos de 5 s.
#[test]
fn serve_stdio_sigterm_sale_con_exit_0() {
    let dir = data_dir_con_perfil("sigterm");

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_bot-edicion"))
        .args(["serve", "--stdio"])
        .env("BOT_EDICION_DATA_DIR", dir.path())
        // stdin PIPED y sin escribir: el hijo espera el initialize del
        // cliente MCP sin EOF (un MCP real escribiría ahí).
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn bot-edicion serve --stdio");

    // Espera mínima de arranque (el hijo no recibe stdin: espera initialize).
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "el servidor debe seguir vivo tras el arranque"
    );

    // SIGTERM vía shell (kill(1) del POSIX: sin dependencias).
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {}", child.id()))
        .status()
        .expect("ejecutar kill");
    assert!(status.success(), "no se pudo enviar SIGTERM");

    let deadline = Instant::now() + Duration::from_secs(5);
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("try_wait tras SIGTERM") {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "serve --stdio no salió en 5 s tras SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit.success(),
        "SIGTERM debe producir exit 0 (código: {:?})",
        exit.code()
    );
}

// ---------------------------------------------------------------------------
// Arranque HTTP (0.4.0): key obligatoria, puerto por env y bind explícito
// ---------------------------------------------------------------------------

/// Puerto libre efímero (bind :0 y soltar: carrera mínima, aceptada en tests).
fn puerto_libre() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind :0")
        .local_addr()
        .expect("addr")
        .port()
}

/// `serve` (HTTP) como hijo con data dir propio y key Bearer VÁLIDA en la
/// env (la obligatoria desde 0.4.0). `port_env` fija `BOT_EDICION_PORT`.
/// El resto de envs nuevas se limpian para no heredar las del contenedor.
fn spawn_serve_http(args: &[&str], port_env: Option<u16>, dir: &Path) -> std::process::Child {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_bot-edicion"));
    cmd.args(["serve"])
        .args(args)
        .env("BOT_EDICION_DATA_DIR", dir)
        .env("BOT_EDICION_HTTP_TOKEN", "k".repeat(64))
        .env_remove("BOT_EDICION_HTTPS_ONLY")
        .env_remove("BOT_EDICION_TRUSTED_PROXIES")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(port) = port_env {
        cmd.env("BOT_EDICION_PORT", port.to_string());
    }
    cmd.spawn().expect("spawn bot-edicion serve (HTTP)")
}

/// Espera (hasta 10 s) a que el puerto acepte TCP.
fn esperar_escuchando(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "serve no abrió el puerto {port} en 10 s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// SIGTERM al hijo y espera de exit 0 en menos de 5 s.
fn terminar_limpio(child: &mut std::process::Child) {
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("kill -TERM {}", child.id()))
        .status()
        .expect("ejecutar kill");
    assert!(status.success(), "no se pudo enviar SIGTERM");
    let deadline = Instant::now() + Duration::from_secs(5);
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("try_wait tras SIGTERM") {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "serve no salió en 5 s tras SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        exit.success(),
        "SIGTERM debe producir exit 0 (código: {:?})",
        exit.code()
    );
}

/// Sin `--bind`, `serve` escucha en `0.0.0.0:<BOT_EDICION_PORT>` (0.4.0):
/// el puerto de la env acepta conexiones (0.0.0.0 cubre loopback) y el hijo
/// sale 0 con SIGTERM.
#[test]
fn serve_http_sin_bind_escucha_en_el_puerto_de_la_env() {
    let dir = data_dir_con_perfil("serve-puerto-env");
    let port = puerto_libre();
    let mut child = spawn_serve_http(&[], Some(port), dir.path());
    esperar_escuchando(port);
    terminar_limpio(&mut child);
}

/// Un `--bind` EXPLÍCITO gana sobre `BOT_EDICION_PORT` (0.4.0): escucha en
/// el bind pedido y el puerto de la env queda SIN abrir.
#[test]
fn serve_http_bind_explicito_gana_sobre_la_env() {
    let dir = data_dir_con_perfil("serve-bind-explicito");
    let bind_port = puerto_libre();
    let mut env_port = puerto_libre();
    if env_port == bind_port {
        env_port = if bind_port == 1 { 2 } else { bind_port - 1 };
    }
    let mut child = spawn_serve_http(
        &["--bind", &format!("127.0.0.1:{bind_port}")],
        Some(env_port),
        dir.path(),
    );
    esperar_escuchando(bind_port);
    // El puerto de la env NO debe estar escuchando (el --bind ganó).
    let addr: std::net::SocketAddr = format!("127.0.0.1:{env_port}").parse().expect("addr");
    assert!(
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_err(),
        "el puerto {env_port} de la env no debió abrirse (ganó --bind {bind_port})"
    );
    terminar_limpio(&mut child);
}
