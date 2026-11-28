//! Sesión de caps: una conexión con captura cruda de comandos entrantes
//! y el envío/espera de comandos arbitrarios (patrón del README 0.3).

use std::time::Duration;

use futures::prelude::*;
use tsclientlib::messages::s2c::InMessage;
use tsclientlib::{
    Connection, Identity, MessageHandle, OutCommandExt, StreamItem, TsError, Version,
};
use tsproto_packets::commands::CommandItem;
use tsproto_packets::packets::{Direction, Flags, OutCommand, PacketType};

use super::guard::CapsGuard;
use super::{CMD_TIMEOUT, Verdict};
use crate::caps::redact::escape_ts3;
use crate::{Args, ClientMode, wait_connected};

/// Un argumento de comando.
#[derive(Clone, Debug)]
pub(crate) enum Arg {
    /// `name=value` (el valor se escapa como el protocolo TS3).
    Val(&'static str, String),
    /// Flag sin valor (p. ej. `-permsid`): se envía como ` -permsid`.
    Flag(&'static str),
}

impl Arg {
    fn name(&self) -> &str {
        match self {
            Self::Val(n, _) | Self::Flag(n) => n,
        }
    }
    fn value(&self) -> Option<&str> {
        match self {
            Self::Val(_, v) => Some(v),
            Self::Flag(_) => None,
        }
    }
}

/// Comando crudo de la matriz: nombre, argumentos y partes de lote (`|`).
#[derive(Clone, Debug, Default)]
pub(crate) struct CmdSpec {
    pub(crate) name: String,
    /// Argumentos de la primera parte, en orden.
    pub(crate) args: Vec<Arg>,
    /// Partes adicionales del lote (`|permid=… permvalue=…`).
    pub(crate) parts: Vec<Vec<Arg>>,
    /// Plazo de espera de la respuesta.
    pub(crate) timeout: Option<Duration>,
}

impl CmdSpec {
    pub(crate) fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            args: Vec::new(),
            parts: Vec::new(),
            timeout: None,
        }
    }

    /// `name=value` con valor en texto.
    pub(crate) fn arg(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.args.push(Arg::Val(name, value.into()));
        self
    }

    /// Flag sin valor (`-permsid`).
    pub(crate) fn flag(mut self, name: &'static str) -> Self {
        self.args.push(Arg::Flag(name));
        self
    }

    /// Añade una parte al lote: `|a=1 b=2`.
    pub(crate) fn part(mut self, part: Vec<Arg>) -> Self {
        self.parts.push(part);
        self
    }

    pub(crate) fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Renderiza el comando tal cual va al cable (con escapes) para la
    /// evidencia; `redact=true` oculta valores `token=`.
    pub(crate) fn render(&self, redact: bool) -> String {
        let mut out = self.name.clone();
        let render_part = |out: &mut String, args: &[Arg], part_start: bool| {
            for (i, a) in args.iter().enumerate() {
                if i > 0 || !part_start {
                    out.push(' ');
                }
                out.push_str(a.name());
                if let Some(v) = a.value() {
                    let value = if redact && a.name() == "token" {
                        "<redacted>"
                    } else {
                        v
                    };
                    out.push('=');
                    out.push_str(&escape_ts3(value));
                }
            }
        };
        render_part(&mut out, &self.args, false);
        for p in &self.parts {
            out.push('|');
            render_part(&mut out, p, true);
        }
        out
    }

    /// Construye el `OutCommand` exacto que se envía.
    fn build_packet(&self) -> OutCommand {
        let mut cmd = OutCommand::new(
            Direction::C2S,
            Flags::empty(),
            PacketType::Command,
            &self.name,
        );
        let write_args = |cmd: &mut OutCommand, args: &[Arg]| {
            for a in args {
                match a {
                    Arg::Val(name, value) => {
                        // El valor real viaja al server (el fork redacta
                        // token= solo en el log de comandos).
                        cmd.write_arg(name, value);
                    }
                    Arg::Flag(name) => {
                        // write_arg con valor vacío no escribe el '='.
                        cmd.write_arg(name, &"");
                    }
                }
            }
        };
        write_args(&mut cmd, &self.args);
        for p in &self.parts {
            cmd.start_new_part();
            write_args(&mut cmd, p);
        }
        cmd
    }
}

/// Resultado completo de un comando enviado y esperado.
#[derive(Clone, Debug)]
pub(crate) struct CmdOutcome {
    pub(crate) verdict: Verdict,
    /// Líneas crudas entrantes entre el envío y la respuesta, en orden
    /// (NOTIFICACIONES primero, `error` al final). SIN redactar: solo en
    /// memoria; redactar antes de persistir.
    pub(crate) raw_in: Vec<String>,
    /// Nombres de mensaje parseados vistos durante la espera.
    pub(crate) events: Vec<&'static str>,
}

impl CmdOutcome {
    /// Valor de `name` en CUALQUIER línea de respuesta (primera aparición).
    pub(crate) fn find_arg_anywhere(&self, name: &str) -> Option<String> {
        for line in &self.raw_in {
            if let Some(v) = arg_of(line, name) {
                return Some(v);
            }
        }
        None
    }
}

/// Valor (des-escapado) del argumento `name` en una línea cruda (primera
/// aparición, primera parte).
pub(crate) fn arg_of(line: &str, name: &str) -> Option<String> {
    let (_line_name, parser) = tsproto_packets::commands::CommandParser::new(line.as_bytes());
    let mut current = Vec::new();
    let mut result = None;
    for item in parser {
        match item {
            CommandItem::NextCommand => {
                if result.is_none() {
                    result = current.first().cloned();
                }
                current.clear();
            }
            CommandItem::Argument(arg) => {
                if arg.name() == name.as_bytes()
                    && result.is_none()
                    && let Ok(v) = arg.value().get_str()
                {
                    current.push(v.into_owned());
                }
            }
        }
    }
    if result.is_none() {
        result = current.first().cloned();
    }
    result
}

/// Rol de la conexión dentro de la matriz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// Admin (identidad enrolada, sgid 9): la matriz completa.
    Admin,
    /// Invitado de las pruebas negativas (I): solo escrituras que se
    /// ESPERAN que falle el server (escape del guard).
    GuestNegative,
    /// Cliente desechable de F/L (identidad temporal).
    Throwaway,
    /// Invitado del antiflood (J, fallback si el admin lo ignora).
    GuestFlood,
    /// Invitado del límite por IP (K): misma identidad (matriz K).
    GuestIpLimit,
    /// Sesión del servidor REAL (0.3R/0.4R) que solo LEE, con la única
    /// excepción del `privilegekeyuse` de la key del ENTORNO (rol del
    /// enrolamiento real; ver [`CapsGuard`](super::guard::CapsGuard)).
    RealEnroll,
}

/// Fallo de conexión con el detalle del rechazo del server (familia K):
/// `(id, msg, línea error reconstruida byte-fiel con extra_msg si lo
/// hubo)`.
#[derive(Clone, Debug)]
pub(crate) struct ConnectFailure {
    /// Mensaje completo para logs.
    pub(crate) display: String,
    /// Rechazo del server durante el handshake, si fue un `error id=…`.
    pub(crate) refusal: Option<(u64, String, String)>,
}

impl ConnectFailure {
    pub(crate) fn new(display: impl Into<String>) -> Self {
        Self {
            display: display.into(),
            refusal: None,
        }
    }
}

/// (id, msg, línea `error` byte-fiel) de un rechazo tipado del handshake
/// (parches 0008+0009: `Error::ConnectTs` lleva msg y extra_msg).
fn refusal_of(e: &tsclientlib::Error) -> Option<(u64, String, String)> {
    if let tsclientlib::Error::ConnectTs {
        id,
        message,
        extra_message,
    } = e
    {
        let mut line = format!("error id={} msg={}", id_num(*id), escape_ts3(message));
        if !extra_message.is_empty() {
            line.push_str(&format!(" extra_msg={}", escape_ts3(extra_message)));
        }
        return Some((id_num(*id), message.clone(), line));
    }
    None
}

/// Una conexión con cinta cruda de todos los comandos entrantes.
pub(crate) struct Session {
    pub(crate) con: Connection,
    /// TODAS las líneas crudas entrantes (sin redactar), en orden.
    pub(crate) tape: Vec<String>,
    pub(crate) role: Role,
    /// Marca de la posición de la cinta al inicio del burst de conexión.
    pub(crate) burst_len: usize,
}

impl Session {
    /// Conecta con el modo de cliente dado y espera el burst inicial
    /// (initserver → channellist…finished → cliententerview → grupos).
    /// `raw_command_events` SIEMPRE activo: la cinta ES la evidencia.
    /// Usa un hardware id DISTINTO por sesión (ver [`hwid_for`]).
    pub(crate) async fn connect(
        args: &Args,
        identity: Identity,
        mode: ClientMode,
        nickname: &str,
        role: Role,
    ) -> Result<Self, ConnectFailure> {
        Self::connect_with_hwid(
            args,
            identity,
            mode,
            nickname,
            role,
            Some(hwid_for(nickname)),
        )
        .await
    }

    /// Como [`Session::connect`], con el hardware id explícito:
    /// `None` = el default de tsclientlib (una CONSTANTE compartida por
    /// todas las conexiones de la librería). El runner lo usa para medir
    /// si el límite de clones de TeaSpeak (`i_client_max_clones_hwid`
    /// frente a `i_client_max_clones_ip`) cuenta por hardware id o por IP.
    pub(crate) async fn connect_with_hwid(
        args: &Args,
        identity: Identity,
        mode: ClientMode,
        nickname: &str,
        role: Role,
        hwid: Option<String>,
    ) -> Result<Self, ConnectFailure> {
        eprintln!("[caps] conectando ({}) como {nickname}…", mode.name());
        let mut options = Connection::build(args.address.as_str())
            .identity(identity)
            .name(nickname.to_string())
            .log_commands(true)
            .raw_command_events(true);
        if let Some(hwid) = hwid {
            options = options.hardware_id(hwid);
        }
        match mode {
            ClientMode::Ts3 => {
                // Defaults de la librería (cliente TS3).
            }
            ClientMode::Teaspeak => {
                options = options
                    .version(Version::Custom {
                        platform: args.client_platform.clone(),
                        version: args.client_version.clone(),
                        signature: Vec::new(),
                    })
                    .teaspeak_client(true);
            }
        }

        let failure = |e: tsclientlib::Error| -> ConnectFailure {
            // Rechazo explícito del server: conservamos la línea `error`
            // byte-fiel (id+msg+extra_msg).
            ConnectFailure {
                display: format!("connect: {e}"),
                refusal: refusal_of(&e),
            }
        };
        let mut con = options.connect().map_err(failure)?;
        let connected = tokio::time::timeout(super::LONG_TIMEOUT, wait_connected(&mut con))
            .await
            .map_err(|_| ConnectFailure::new("timeout esperando la conexión"))?
            .map_err(|e| {
                // Rechazo explícito del server DURANTE el handshake (p.
                // ej. el 521 del límite de clones por IP).
                ConnectFailure {
                    display: format!("durante la conexión: {e}"),
                    refusal: refusal_of(&e),
                }
            })?;
        if !connected {
            return Err(ConnectFailure::new(
                "la conexión terminó antes del initserver",
            ));
        }

        let mut session = Self {
            con,
            tape: Vec::new(),
            role,
            burst_len: 0,
        };
        // El burst inicial también se graba en la cinta: drena eventos
        // hasta channellistfinished + grupos propios.
        session.drain_until_channel_list().await;
        session.drain_own_groups().await;
        session.burst_len = session.tape.len();
        Ok(session)
    }

    /// Siguiente evento; las líneas crudas se graban en la cinta y NO se
    /// devuelven (la cinta es la fuente de verdad). `Ok(None)` = la
    /// conexión se cerró.
    async fn next(&mut self) -> Result<Option<StreamItem>, String> {
        loop {
            let item = match self.con.events().next().await {
                None => return Ok(None),
                Some(Err(e)) => return Err(format!("error de red: {e}")),
                Some(Ok(item)) => item,
            };
            match item {
                StreamItem::RawCommand(line) => self.tape.push(line),
                other => return Ok(Some(other)),
            }
        }
    }

    /// Drena eventos hasta `channellistfinished` (máx 10 s), grabando la
    /// cinta (el árbol inicial es parte de la evidencia/fixtures).
    async fn drain_until_channel_list(&mut self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                eprintln!("[caps] WARN timeout esperando channellistfinished");
                return;
            }
            match tokio::time::timeout(remaining, self.next()).await {
                Err(_) => return,
                Ok(Err(e)) => {
                    eprintln!("[caps] WARN durante el burst: {e}");
                    return;
                }
                Ok(Ok(None)) => return,
                Ok(Ok(Some(item))) => {
                    crate::log_stream_item(&item);
                    if let StreamItem::MessageEvent(msg) = &item
                        && msg.get_command_name() == "channellistfinished"
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Drena hasta 3 s esperando la asignación de grupos por defecto
    /// (`notifyclientupdated`), como el modo stay.
    async fn drain_own_groups(&mut self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let groups_ready = |con: &Connection| {
                con.get_state()
                    .ok()
                    .and_then(|b| b.clients.get(&b.own_client))
                    .is_some_and(|c| {
                        c.server_groups.iter().any(|g| g.0 != 0) || c.channel_group.0 != 0
                    })
            };
            if groups_ready(&self.con) || deadline <= tokio::time::Instant::now() {
                return;
            }
            match tokio::time::timeout(Duration::from_millis(200), self.next()).await {
                Err(_) => continue,
                Ok(Err(_)) | Ok(Ok(None)) => return,
                Ok(Ok(Some(item))) => crate::log_stream_item(&item),
            }
        }
    }

    /// Snapshot de la cinta (para el burst de conexión).
    pub(crate) fn burst_lines(&self) -> Vec<String> {
        self.tape[..self.burst_len].to_vec()
    }

    /// Resumen del propio cliente desde el Book (cldbid/clid/grupos).
    pub(crate) fn own_summary(&self) -> Result<(u64, u64, Vec<u64>, u64), String> {
        let book = self
            .con
            .get_state()
            .map_err(|e| format!("get_state: {e}"))?;
        let me = book
            .clients
            .get(&book.own_client)
            .ok_or("sin cliententerview propio (quirk TeaSpeak issue #12)")?;
        let mut groups: Vec<u64> = me.server_groups.iter().map(|g| g.0).collect();
        groups.sort_unstable();
        Ok((me.database_id.0, me.id.0.into(), groups, me.channel_group.0))
    }

    /// Canal por defecto (para mover clientes fuera de [mcp-test] antes
    /// de borrar).
    pub(crate) fn default_channel(&self) -> Result<u64, String> {
        let book = self
            .con
            .get_state()
            .map_err(|e| format!("get_state: {e}"))?;
        book.channels
            .values()
            .find(|c| c.is_default.unwrap_or(false))
            .map(|c| c.id.0)
            .ok_or_else(|| "sin canal por defecto".into())
    }

    /// Envía un comando COMPROBADO por el guard y espera su respuesta.
    /// Devuelve el veredicto (enriquecido con el `error` crudo) y las
    /// líneas crudas de la respuesta.
    pub(crate) async fn send(
        &mut self,
        spec: &CmdSpec,
        guard: &CapsGuard,
    ) -> Result<CmdOutcome, String> {
        // DISCIPLINA: el guard rechaza la petición ANTES de enviarla.
        guard.check(spec, self.role)?;
        let tape_pos = self.tape.len();
        let handle = spec
            .build_packet()
            .send_with_result(&mut self.con)
            .map_err(|e| format!("enviando {}: {e}", spec.name))?;
        let timeout = spec.timeout.unwrap_or(CMD_TIMEOUT);
        let deadline = tokio::time::Instant::now() + timeout;
        let mut events: Vec<&'static str> = Vec::new();
        let mut correlated: Option<std::result::Result<(), tsclientlib::CommandError>> = None;
        let mut uncorrelated: Option<(TsError, Option<u32>)> = None;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let next = match tokio::time::timeout(remaining, self.next()).await {
                Err(_) => break,
                Ok(Ok(None)) => {
                    return Err(format!(
                        "la conexión se cerró esperando la respuesta de {}",
                        spec.name
                    ));
                }
                Ok(Ok(Some(item))) => item,
                Ok(Err(e)) => {
                    // Error de red: devolvemos timeout con nota; el runner
                    // decide si la conexión murió.
                    eprintln!("[caps] WARN red esperando {}: {e}", spec.name);
                    break;
                }
            };
            match next {
                StreamItem::MessageResult(h, res) if h == handle => {
                    correlated = Some(res);
                    break;
                }
                StreamItem::MessageEvent(InMessage::CommandError(msg)) => {
                    if let Some(part) = msg.iter().next()
                        && part.return_code.is_none()
                    {
                        // Comandos en serie: sin return_code es la nuestra.
                        uncorrelated = Some((part.id, part.missing_permission_id.map(|p| p.0)));
                        break;
                    }
                }
                StreamItem::MessageEvent(msg) => {
                    events.push(msg.get_command_name());
                }
                other => crate::log_stream_item(&other),
            }
        }

        let raw_in = self.tape[tape_pos..].to_vec();
        let verdict = build_verdict(correlated, uncorrelated, &raw_in);
        Ok(CmdOutcome {
            verdict,
            raw_in,
            events,
        })
    }

    /// Envía SIN esperar (para el ramp de antiflood). Devuelve el handle.
    /// El guard TAMBIÉN aplica (disciplina incluso bajo flood).
    pub(crate) fn fire(
        &mut self,
        spec: &CmdSpec,
        guard: &CapsGuard,
    ) -> Result<MessageHandle, String> {
        guard.check(spec, self.role)?;
        spec.build_packet()
            .send_with_result(&mut self.con)
            .map_err(|e| format!("enviando {}: {e}", spec.name))
    }

    /// Drena eventos un instante; devuelve:
    /// * el número de `MessageResult` Ok,
    /// * el primer `MessageResult` Err (veredicto crudo) si lo hay,
    /// * `connection_closed` si el stream acabó.
    pub(crate) async fn drain_for(
        &mut self,
        duration: Duration,
    ) -> Result<(usize, Option<(MessageHandle, Verdict)>, bool), String> {
        let deadline = tokio::time::Instant::now() + duration;
        let mut ok_count = 0usize;
        let mut first_err = None;
        let mut closed = false;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let next = match tokio::time::timeout(remaining, self.next()).await {
                Err(_) => break,
                Ok(Ok(None)) => {
                    closed = true;
                    break;
                }
                Ok(Ok(Some(item))) => item,
                Ok(Err(_)) => {
                    // Errores de red transitorios: seguimos drenando.
                    continue;
                }
            };
            match next {
                StreamItem::MessageResult(_, Ok(())) => {
                    ok_count += 1;
                }
                StreamItem::MessageResult(handle, Err(e)) => {
                    if first_err.is_none() {
                        let verdict = Verdict::Error {
                            id: e.error as u64,
                            name: Some(format!("{:?}", e.error)),
                            msg: None,
                            extra: None,
                            failed_permid: e.missing_permission.map(|p| p.0),
                        };
                        first_err = Some((handle, verdict));
                    }
                }
                StreamItem::DisconnectedTemporarily(reason) => {
                    eprintln!("[caps] WARN desconexión temporal ({reason:?})");
                    closed = true;
                }
                other => crate::log_stream_item(&other),
            }
        }
        Ok((ok_count, first_err, closed))
    }

    /// Primera línea `error id=…` de la cinta desde `pos` (para el
    /// antiflood: el msg crudo del primer rechazo).
    pub(crate) fn first_error_line_after(&self, pos: usize) -> Option<String> {
        self.tape[pos..]
            .iter()
            .find(|l| l.starts_with("error "))
            .cloned()
    }

    /// Desconecta limpio y drena el stream.
    pub(crate) async fn disconnect(&mut self) -> Result<(), String> {
        crate::disconnect_clean(&mut self.con).await
    }

    /// Largo de la cinta (marca para `last_error_line_after`).
    pub(crate) fn tape_len(&self) -> usize {
        self.tape.len()
    }
}

/// Hardware id por sesión. tsclientlib envía por defecto un hwid FIJO
/// (idéntico para TODAS las conexiones del proceso), y TeaSpeak limita
/// conexiones «clon» por hardware id (`i_client_max_clones_hwid`, config
/// `ignore_max_clone_permissions: 0`): sin esto, nuestras propias
/// conexiones se rechazan entre sí con `error id=521` (too many clones
/// already connected) — evidencia del run previo de 0.4. Derivado
/// determinista del nickname (mismo formato que el default: dos bloques
/// de 32 hex separados por coma).
pub(crate) fn hwid_for(nickname: &str) -> String {
    format!(
        "{:016x}{:016x},{:016x}{:016x}",
        fnv64(&format!("{nickname}/a")),
        fnv64(&format!("{nickname}/b")),
        fnv64(&format!("{nickname}/c")),
        fnv64(&format!("{nickname}/d")),
    )
}

/// FNV-1a 64 (suficiente para derivar ids deterministas; no cripto).
fn fnv64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Convierte un `TsError` a su id numérico del protocolo (el enum lleva
/// discriminantes explícitos: el cast es exacto).
fn id_num(e: TsError) -> u64 {
    e as u64
}

/// Construye el veredicto combinando la respuesta correlada (return_code,
/// sin msg), el error sin correlar (con msg) y la línea `error` cruda
/// (id+msg+failed_permid completos; la fuente más fiel).
fn build_verdict(
    correlated: Option<std::result::Result<(), tsclientlib::CommandError>>,
    uncorrelated: Option<(TsError, Option<u32>)>,
    raw_in: &[String],
) -> Verdict {
    // 1) La(s) línea(s) `error` cruda(s) de la respuesta: veredicto
    // canónico. Manda SOBRE la correlada porque TeaSpeak responde a los
    // comandos multiparte con UNA línea `error` con partes `|`-separadas
    // (una por parte del comando), y la librería emite un MessageResult
    // POR PARTE: romper en el primero puede esconder un error en una
    // parte posterior.
    if let Some(v) = raw_in
        .iter()
        .rev()
        .filter(|l| l.starts_with("error"))
        .find_map(|l| parse_error_line(l))
    {
        return v;
    }
    // 2) Respuesta correlada por return_code.
    if let Some(res) = correlated {
        return match res {
            Ok(()) => Verdict::Ok,
            Err(e) => Verdict::Error {
                id: e.error as u64,
                name: Some(format!("{:?}", e.error)),
                msg: None,
                extra: None,
                failed_permid: e.missing_permission.map(|p| p.0),
            },
        };
    }
    // 3) Error sin correlar (con msg completo).
    if let Some((id, permid)) = uncorrelated {
        return Verdict::Error {
            id: id as u64,
            name: Some(format!("{id:?}")),
            msg: None,
            extra: None,
            failed_permid: permid,
        };
    }
    Verdict::Timeout
}

/// Parsea una línea `error id=N msg=… [extra_msg=…] [failed_permid=N]`,
/// consciente de las PARTES (`|`): TeaSpeak contesta a un comando
/// multiparte con una sola línea `error` cuyas partes llevan cada `id`
/// (la primera con return_code, el resto sin él). El veredicto es el
/// PRIMER id no cero de cualquier parte; si todas son `id=0`, `Ok`.
pub(crate) fn parse_error_line(line: &str) -> Option<Verdict> {
    let (_name, parser) = tsproto_packets::commands::CommandParser::new(line.as_bytes());
    let mut parts: Vec<Vec<(String, String)>> = vec![Vec::new()];
    for item in parser {
        match item {
            tsproto_packets::commands::CommandItem::NextCommand => parts.push(Vec::new()),
            tsproto_packets::commands::CommandItem::Argument(arg) => {
                if let Ok(v) = arg.value().get_str() {
                    parts.last_mut().expect("siempre hay una parte").push((
                        String::from_utf8_lossy(arg.name()).into_owned(),
                        v.into_owned(),
                    ));
                }
            }
        }
    }
    let get = |part: &[(String, String)], key: &str| {
        part.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };
    for part in &parts {
        let Some(id): Option<u64> = get(part, "id").and_then(|v| v.parse().ok()) else {
            continue;
        };
        if id == 0 {
            continue;
        }
        return Some(Verdict::Error {
            id,
            name: None,
            msg: get(part, "msg"),
            extra: get(part, "extra_msg"),
            failed_permid: get(part, "failed_permid").and_then(|p| p.parse().ok()),
        });
    }
    // Solo llega aquí si todas las partes con `id` son cero.
    if parts.iter().any(|p| get(p, "id").is_some()) {
        return Some(Verdict::Ok);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_escapa_y_redacta() {
        let spec = CmdSpec::new("channelcreate")
            .arg("channel_name", "[mcp-test] root niño")
            .arg("channel_topic", "a|b/c");
        assert_eq!(
            spec.render(false),
            "channelcreate channel_name=[mcp-test]\\sroot\\sniño channel_topic=a\\pb\\/c"
        );
    }

    #[test]
    fn render_flag_y_partes() {
        let spec = CmdSpec::new("servergroupaddperm")
            .arg("sgid", "21")
            .arg("permsid", "b_channel_create_temporary")
            .arg("permvalue", "1")
            .arg("permnegated", "0")
            .arg("permskip", "0")
            .part(vec![
                Arg::Val("permsid", "i_client_max_channels".into()),
                Arg::Val("permvalue", "5".into()),
                Arg::Val("permnegated", "0".into()),
                Arg::Val("permskip", "0".into()),
            ]);
        let rendered = spec.render(false);
        assert!(
            rendered.starts_with("servergroupaddperm sgid=21 permsid=b_channel_create_temporary")
        );
        assert!(rendered.contains("|permsid=i_client_max_channels permvalue=5"));
    }

    #[test]
    fn render_redacta_token() {
        let spec = CmdSpec::new("privilegekeyuse").arg("token", "SECRETTOKEN123");
        assert_eq!(spec.render(true), "privilegekeyuse token=<redacted>");
        // Sin redactar (solo memoria): el valor visible.
        assert_eq!(spec.render(false), "privilegekeyuse token=SECRETTOKEN123");
    }

    #[test]
    fn arg_of_encuentra_valores() {
        assert_eq!(arg_of("cid=16", "cid").as_deref(), Some("16"));
        assert_eq!(
            arg_of(
                "error id=2568 msg=insufficient\\sclient\\spermissions failed_permid=136",
                "msg"
            )
            .as_deref(),
            Some("insufficient client permissions")
        );
        assert_eq!(
            arg_of("error id=2568 msg=x failed_permid=136", "failed_permid").as_deref(),
            Some("136")
        );
        assert_eq!(
            arg_of("notifytokenlist token=abc token_type=0", "token_type").as_deref(),
            Some("0")
        );
        // Primera parte de un multi-part.
        assert_eq!(
            arg_of("permid=1 v=1|permid=2 v=2", "v").as_deref(),
            Some("1")
        );
    }

    #[test]
    fn parse_error_line_ok_y_error() {
        assert_eq!(parse_error_line("error id=0 msg=ok"), Some(Verdict::Ok));
        let v = parse_error_line("error id=3857 msg=token\\shas\\sreached\\sits\\suse\\slimit")
            .unwrap();
        match v {
            Verdict::Error { id, msg, .. } => {
                assert_eq!(id, 3857);
                assert_eq!(msg.as_deref(), Some("token has reached its use limit"));
            }
            other => panic!("veredicto inesperado: {other:?}"),
        }
    }

    #[test]
    fn parse_error_line_multiparte() {
        // TeaSpeak: una línea `error` con una parte por cada parte del
        // comando multiparte (la primera con return_code, el resto sin él).
        let line = "error id=1542 msg=missing\\srequired\\sparameter \
                    extra_msg=permid return_code=14|id=0 msg=ok|id=0 msg=ok";
        match parse_error_line(line).unwrap() {
            Verdict::Error { id, msg, extra, .. } => {
                assert_eq!(id, 1542);
                assert_eq!(msg.as_deref(), Some("missing required parameter"));
                assert_eq!(extra.as_deref(), Some("permid"));
            }
            other => panic!("veredicto inesperado: {other:?}"),
        }
        // El error puede estar en una parte POSTERIOR (la primera ok).
        let line = "error id=0 msg=ok return_code=7|id=1542 msg=missing\\srequired\\sparameter";
        match parse_error_line(line).unwrap() {
            Verdict::Error { id, .. } => assert_eq!(id, 1542),
            other => panic!("veredicto inesperado: {other:?}"),
        }
        // Todas las partes ok → Ok.
        let line = "error id=0 msg=ok return_code=7|id=0 msg=ok";
        assert_eq!(parse_error_line(line), Some(Verdict::Ok));
    }

    #[test]
    fn hwid_por_sesion_distinto_y_estable() {
        let a = hwid_for("[mcp-test] throwaway");
        let b = hwid_for("[mcp-test] guest-neg");
        assert_ne!(a, b);
        assert_eq!(a, hwid_for("[mcp-test] throwaway"));
        // Formato del default de tsclientlib: 32hex,32hex.
        let (left, right) = a.split_once(',').expect("coma separadora");
        assert_eq!(left.len(), 32);
        assert_eq!(right.len(), 32);
        assert!(left.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
