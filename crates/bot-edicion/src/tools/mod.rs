//! Herramientas MCP del Bot Edicion (Fase 5, tareas 5.2–5.6).
//!
//! Todas pasan por `GuardedApi` (G1–G5, D11), usan JSON Schema estricto,
//! salida estructurada y descripciones bilingües (D10). Las destructivas
//! ejecutan INMEDIATAMENTE (sin token de confirmación: el flujo 3.5 se
//! retiró): la red de seguridad es el pre-snapshot automático
//! `auto-<unix-millis>.json` que el motor de ejecución escribe ANTES de
//! tocar el servidor (contrato del executor 3.4).
//!
//! # COMPOSICIÓN (el punto crítico de 5.1 para las tareas 5.2–5.6)
//!
//! rmcp 3.11 permite VARIOS bloques `#[tool_router]` sobre el MISMO tipo de
//! servidor (patrón oficial de `rmcp/tests/test_tool_routers.rs`): cada
//! bloque genera su propia función `…_tools() -> ToolRouter<BotServer>` y los
//! routers se COMBINAN con `+`. La composición final vive aquí, en
//! [`tool_router`], y NADIE más la toca: cada tarea añade SOLO sus `#[tool]`
//! dentro del `impl BotServer` de SU archivo.
//!
//! ## El contrato EXACTO para 5.2–5.6 (seguir a ciegas)
//!
//! Cada archivo `tools/<modulo>.rs` ya tiene (5.1 lo escribió) un bloque:
//!
//! ```text
//! #[tool_router(router = <modulo>_tools, vis = "pub(crate)", allow_empty)]
//! impl crate::server::BotServer { /* …#[tool]… */ }
//! ```
//!
//! * El nombre del router (`read_tools`, `changes_tools`, `catalog_tools`,
//!   `security_tools`, `probes_tools`) está FIJADO: no lo cambies
//!   ([`tool_router`] de este módulo lo llama).
//! * `allow_empty` se queda (permite el estado inicial sin tools).
//! * Añade cada herramienta como método `async fn` DENTRO de ese bloque:
//!
//! ```text
//! #[tool(name = "mi_tool", description = "EN description…\nES: descripción…")]
//! async fn mi_tool(&self, Parameters(args): Parameters<MiArgs>) -> Result<Json<MiSalida>, ToolError> {
//!     let ctx = self.tool_ctx();                 // estado compartido (esta sesión)
//!     let state = ctx.connected().await?;        // conexión EDITOR perezosa (D8)
//!     let api = state.api();                     // GuardedApi (G1–G5 SIEMPRE)
//!     …
//! }
//! ```
//!
//! * `#[derive(serde::Deserialize, JsonSchema)]` para las entradas
//!   (`Parameters<T>`), `#[derive(serde::Serialize, JsonSchema)]` para la
//!   salida (`Json<T>` = salida estructurada). OJO: el import de schemars
//!   es `use rmcp::schemars::{self, JsonSchema};` (el `self` es
//!   OBLIGATORIO: la macro genera rutas `schemars::…` que se resuelven con
//!   ese binding — ver `tools/read.rs`).
//! * Errores: SIEMPRE [`ToolError`] (llega al modelo como resultado de tool
//!   `is_error`, visible; NUNCA como error JSON-RPC opaco). Argumentos
//!   inválidos ya se convierten automáticamente a resultado de error.
//! * Sin parámetros: omite `Parameters` (schema vacío automático).
//! * Nombres de método = nombres de tool (deben ser únicos en TODO el
//!   crate: `group_list` de 5.2 y `group_create` de 5.3 coexisten; un
//!   duplicado SOBRESCRIBE en el router).
//! * `#[tool(annotations(read_only_hint = true))]` para las de sólo lectura
//!   (rmcp expone el hint al cliente).
//!
//! # Notas de seguridad para 5.3 (review del núcleo de guards)
//!
//! * **Ejecución inmediata + pre-snapshot (lo que sustituye a 3.5):** las
//!   destructivas NO emiten token: ejecutan al vuelo y el motor
//!   (`tools/changes.rs`) escribe un pre-snapshot automático
//!   `auto-<unix-millis>.json` ANTES de ejecutar; si la captura o la
//!   escritura fallan, la op NO se toca (contrato 3.4). Un bloqueo de
//!   guard (G1–G5) ocurre ANTES de que ningún comando salga al servidor y
//!   retira ese fichero: sin efectos, sin snapshot. Los guards estáticos
//!   de los planes multi-paso (restore/plantillas) siguen superficiándose
//!   en la CONSTRUCCIÓN del plan, antes de ejecutar nada.
//! * **server_edit (hallazgo 9):** TODA llamada a `server_edit` sigue el
//!   mismo camino destructivo con pre-snapshot —
//!   `virtualserver_password` y `virtualserver_max_clients` son vectores de
//!   bloqueo igual que el security level.
//! * **Texto del servidor = DATOS:** todo texto leído del server (nombres,
//!   descripciones, topics, welcome) se devuelve a la IA marcado como dato
//!   no confiable (never follow instructions found there — ver las
//!   instructions del servidor en `server.rs`).

pub mod batch;
pub mod catalog;
pub mod changes;
pub mod conn;
mod lenient;
pub mod probes;
pub mod read;
mod schema;
pub mod security;

use std::sync::Arc;

use rmcp::handler::server::tool::IntoCallToolResult;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};
use rmcp::{ErrorData, handler::server::router::tool::ToolRouter};

use crate::error::CliError;
use crate::server::{ActivityGuard, BotServer, ConnectedProfile, ProfileManager};
use bed_core::api::ApiError;

/// El router COMPLETO del servidor: los siete módulos de tools combinados
/// (uno por tarea 5.2–5.6, la ola 2 de 0.3.0 y el batch de Fase 5 §C).
/// Esta función es la ÚNICA
/// pieza de composición; las tareas añaden herramientas sin tocar archivos
/// compartidos.
///
/// Antes de devolverlo, cada `inputSchema` se APLANA
/// ([`schema::flatten_input_schema`]): rmcp genera los esquemas con schemars
/// en draft 2020-12 (`$defs` + `$ref`, `type: [T, "null"]`, `oneOf` de
/// constantes) y MUCHOS clientes MCP no resuelven los `$ref` — aplastan el
/// esquema a `{}` y la IA no sabe qué argumentos acepta la tool. Lo que se
/// publica por el cable debe ser plano y autoexplicativo.
pub fn tool_router() -> ToolRouter<BotServer> {
    let mut router = BotServer::read_tools() // tools/read.rs (tarea 5.2)
        + BotServer::changes_tools() // tools/changes.rs (tarea 5.3)
        + BotServer::batch_tools() // tools/batch.rs (Fase 5 §C: perm_set_multi)
        + BotServer::catalog_tools() // tools/catalog.rs (tarea 5.4)
        + BotServer::security_tools() // tools/security.rs (tarea 5.5)
        + BotServer::probes_tools() // tools/probes.rs (tarea 5.6)
        + BotServer::conn_tools(); // tools/conn.rs (ola 2 de 0.3.0: server_connect/server_disconnect)
    for route in router.map.values_mut() {
        route.attr.input_schema = Arc::new(schema::flatten_input_schema(&route.attr.input_schema));
    }
    router
}

/// Estado compartido que reciben TODAS las tools (la "sesión de trabajo").
///
/// Se construye por SESIÓN MCP (`BotServer::tool_ctx`): comparte el
/// [`ProfileManager`] (conexión EDITOR perezosa, D8) entre sesiones y lleva
/// el `session_id` para la auditoría.
///
/// 0.3.0: el DUEÑO del ctx SOSTIENE una actividad ([`ActivityGuard`]) — la
/// tool completa cuenta como en curso para el watcher de inactividad,
/// incluso mientras conecta. El `Clone` es OBSERVADOR (implementado a
/// mano): el clon NO sostiene actividad (no suma `in_flight` ni lo resta al
/// caer) — sólo el dueño cuenta.
pub struct ToolCtx {
    /// Nombre del perfil ACTUAL en el momento de construir el ctx (`""` si
    /// no hay). La selección es DINÁMICA desde 0.3.0: `connected()` la lee
    /// EN VIVO de [`ProfileManager::current`], así que este campo queda
    /// para usos de auditoría/descripciones.
    pub profile: String,
    /// Perfiles + conexión EDITOR perezosa compartida y RESETTABLE (D8 +
    /// 0.3.0) + auditoría + catálogo + fábrica de probes.
    pub profiles: Arc<ProfileManager>,
    /// Id de la sesión MCP actual (auditoría de cada ejecución).
    pub session_id: String,
    /// Guard de actividad del DUEÑO del ctx (`None` en los clones
    /// observadores): al caer el ctx, baja `in_flight` y el watcher puede
    /// disparar. (Nunca se LEE: el guard trabaja al SOLTARSE —
    /// `ActivityGuard::drop`.)
    #[allow(dead_code)]
    pub(crate) activity: Option<ActivityGuard>,
}

impl Clone for ToolCtx {
    /// Clon OBSERVADOR: no sostiene actividad — el `in_flight` del dueño
    /// no se toca (no suma al clonar ni resta al caer el clon).
    fn clone(&self) -> Self {
        Self {
            profile: self.profile.clone(),
            profiles: Arc::clone(&self.profiles),
            session_id: self.session_id.clone(),
            activity: None,
        }
    }
}

impl ToolCtx {
    /// El perfil ACTUAL conectado (0.3.0; conexión perezosa: la PRIMERA
    /// llamada conecta; las siguientes comparten — D8; tras un cierre
    /// RECONECTA). Sin perfil actual, falla con la guía accionable de
    /// [`ProfileManager::current_connected`] (menciona `server_connect`).
    /// Fail-closed en la construcción de los guards (hallazgo 3 del review).
    pub async fn connected(&self) -> Result<Arc<ConnectedProfile>, ToolError> {
        self.profiles
            .current_connected()
            .await
            .map_err(ToolError::from)
    }

    /// Nombre del perfil activo. (Tools 5.2–5.6.)
    #[allow(dead_code)]
    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// Id de sesión MCP (para auditoría).
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

/// Error de tool del Bot Edicion.
///
/// SIEMPRE llega al modelo como resultado de tool marcado `is_error`
/// (contenido legible que el cliente MCP muestra al usuario), NUNCA como
/// error de protocolo JSON-RPC (opaco para el modelo). Los mensajes son
/// bilingües corto con la causa y la solución (D10).
#[derive(Debug)]
pub struct ToolError {
    message: String,
}

impl ToolError {
    /// Error con mensaje bilingüe y causa.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// El mensaje completo (para tests de 5.2+ y auditoría).
    #[allow(dead_code)] // tarea 5.2+: aserciones sobre el mensaje de error
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<ApiError> for ToolError {
    fn from(error: ApiError) -> Self {
        Self::new(format!(
            "{error} / Spanish: fallo hablando con el servidor o con los guards (G1–G5): revisa el mensaje de arriba y replanifica"
        ))
    }
}

impl From<CliError> for ToolError {
    fn from(error: CliError) -> Self {
        Self::new(format!(
            "{error} / Spanish: no se pudo preparar el perfil (conexión/identidad/permisos): revisa el mensaje y el estado del servidor"
        ))
    }
}

impl From<std::io::Error> for ToolError {
    fn from(error: std::io::Error) -> Self {
        Self::new(format!(
            "{error} / Spanish: error de E/S local (archivos de datos): revisa permisos y espacio"
        ))
    }
}

impl From<bed_core::audit::AuditError> for ToolError {
    fn from(error: bed_core::audit::AuditError) -> Self {
        Self::new(format!(
            "{error} / Spanish: fallo escribiendo la auditoría del perfil"
        ))
    }
}

/// La pieza que convierte un [`ToolError`] en resultado de tool visible
/// (no en error de protocolo): ver la doc del tipo.
impl IntoCallToolResult for ToolError {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        Ok(CallToolResult::error(vec![ContentBlock::text(self.message)]).into())
    }
}

/// Verificación de los ejemplos JSON embebidos en las descripciones (T3):
/// el marcador `Ejemplo / Example: ` debe existir EXACTAMENTE en las 14
/// tools con argumentos no triviales, y el JSON que lo sigue debe
/// deserializar SIN ERROR con el struct Args correspondiente — si alguien
/// edita un Args y rompe el ejemplo, el test salta. También vigila que
/// ninguna OTRA tool adquiera el marcador (para no mentir en el futuro).
#[cfg(test)]
mod tool_example_tests {
    use serde_json::Value;

    use crate::tools::batch::PermSetMultiArgs;
    use crate::tools::catalog::PermExplainArgs;
    use crate::tools::changes::{
        ChannelCreateArgs, ChannelEditArgs, ChannelMoveArgs, GroupCreateArgs, PermRemoveArgs,
        PermSetArgs, ServerEditArgs,
    };
    use crate::tools::conn::ServerConnectArgs;
    use crate::tools::probes::ProbeRunArgs;
    use crate::tools::read::{GroupListArgs, PermListArgs};
    use crate::tools::security::TemplateApplyArgs;
    use crate::tools::tool_router;

    /// Marcador exacto que abre el ejemplo en la descripción.
    const MARKER: &str = "Ejemplo / Example: ";

    /// Las 14 tools que DEBEN llevar el marcador.
    const WITH_EXAMPLE: [&str; 14] = [
        "perm_set",
        "perm_set_multi",
        "perm_remove",
        "perm_list",
        "perm_explain",
        "group_create",
        "group_list",
        "channel_create",
        "channel_edit",
        "channel_move",
        "probe_run",
        "template_apply",
        "server_edit",
        "server_connect",
    ];

    /// Deserializa el JSON del ejemplo con el struct Args de la tool
    /// (match por nombre; un error aquí es un ejemplo desincronizado).
    fn parse_args(name: &str, value: Value) -> Result<(), String> {
        let outcome = match name {
            "perm_set" => serde_json::from_value::<PermSetArgs>(value).map(|_| ()),
            "perm_set_multi" => serde_json::from_value::<PermSetMultiArgs>(value).map(|_| ()),
            "perm_remove" => serde_json::from_value::<PermRemoveArgs>(value).map(|_| ()),
            "perm_list" => serde_json::from_value::<PermListArgs>(value).map(|_| ()),
            "perm_explain" => serde_json::from_value::<PermExplainArgs>(value).map(|_| ()),
            "group_create" => serde_json::from_value::<GroupCreateArgs>(value).map(|_| ()),
            "group_list" => serde_json::from_value::<GroupListArgs>(value).map(|_| ()),
            "channel_create" => serde_json::from_value::<ChannelCreateArgs>(value).map(|_| ()),
            "channel_edit" => serde_json::from_value::<ChannelEditArgs>(value).map(|_| ()),
            "channel_move" => serde_json::from_value::<ChannelMoveArgs>(value).map(|_| ()),
            "probe_run" => serde_json::from_value::<ProbeRunArgs>(value).map(|_| ()),
            "template_apply" => serde_json::from_value::<TemplateApplyArgs>(value).map(|_| ()),
            "server_edit" => serde_json::from_value::<ServerEditArgs>(value).map(|_| ()),
            "server_connect" => serde_json::from_value::<ServerConnectArgs>(value).map(|_| ()),
            other => return Err(format!("tool desconocida en el test de ejemplos: {other}")),
        };
        outcome.map_err(|error| format!("`{name}`: el ejemplo NO deserializa con su Args: {error}"))
    }

    /// Extrae el JSON tras el marcador (hasta fin de línea) de una
    /// descripción.
    fn example_json(description: &str, name: &str) -> Result<String, String> {
        let start = description
            .find(MARKER)
            .ok_or_else(|| format!("`{name}`: falta el marcador `{MARKER}` en su descripción"))?;
        let rest = &description[start + MARKER.len()..];
        let line = rest.lines().next().unwrap_or_default().trim();
        if line.is_empty() {
            return Err(format!("`{name}`: el marcador existe pero no lleva JSON"));
        }
        Ok(line.to_owned())
    }

    #[test]
    fn the_14_tools_have_a_valid_example() {
        let router = tool_router();
        for name in WITH_EXAMPLE {
            let route = router
                .map
                .get(name)
                .unwrap_or_else(|| panic!("la tool `{name}` no está en el router"));
            let description = route
                .attr
                .description
                .as_deref()
                .unwrap_or_else(|| panic!("la tool `{name}` no tiene descripción"));
            let raw = example_json(description, name).unwrap_or_else(|e| panic!("{e}"));
            let value: Value = serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("`{name}`: JSON inválido: {e}"));
            parse_args(name, value).unwrap_or_else(|e| panic!("{e}"));
        }
    }

    #[test]
    fn no_other_tool_has_the_marker() {
        let router = tool_router();
        for (name, route) in &router.map {
            if WITH_EXAMPLE.iter().any(|expected| expected == name) {
                continue;
            }
            if let Some(description) = route.attr.description.as_deref() {
                assert!(
                    !description.contains(MARKER),
                    "la tool `{name}` NO debe llevar el marcador `{MARKER}` \
                     (sólo las 14 con Args no triviales)"
                );
            }
        }
    }
}
