//! Códec del protocolo TS3/TeaSpeak (tarea 1.1).
//!
//! Escape/unescape de valores, entradas múltiples separadas por `|`,
//! pares clave=valor, `permid` opcional (posición como fallback), bit
//! `0x8000` = permiso "grant" y límites de categoría con `group_id_end`.
//! Referencia de formatos: `crates/bed-conn/tests/fixtures/` y
//! `docs/capabilities.md`.
//!
//! # Formato de línea (evidencia en fixtures reales de TeaSpeak 1.5.6)
//!
//! - Los valores van con la tabla de escapes completa de TS3 (ver
//!   [`escape_value`]); todo lo demás viaja como UTF-8 crudo (emojis,
//!   `[cspacer01]┏╋…`, U+0332 en permnames de las capturas `_ts3`).
//! - Las entradas múltiples se separan con `|` crudo (los `|` literales de un
//!   valor van escapados como `\p`, así que trocear por `|` crudo es seguro).
//! - Los tokens se separan por espacio crudo (los espacios reales son `\s`).
//! - Un token SIN `=` y que no empieza por `-` es una clave con valor vacío:
//!   así envía el servidor campos vacíos (`channel_topic`, `client_meta_data`,
//!   `invokeruid`; ver `channellist*.txt`).
//! - Si el primer token contiene `=` o empieza por `-`, la línea no tiene
//!   nombre de comando (`name` queda vacío y el token se procesa como campo o
//!   flag normal). Es la convención del parser de referencia `tsproto`
//!   (`CommandParser::new` en el fork vendido) y cubre respuestas tipo
//!   `permid=92` o `version=1.5.6 …`.
//!
//! # Permisos (D6)
//!
//! - `permid` trae el bit 15 (`0x8000`) activado cuando la entrada es la
//!   mitad "grant" del par; [`parse_permid`] lo separa en `(id, is_grant)`.
//! - `permissionlist` llega como UN solo `notifypermissionlist` cuyas parts
//!   alternan marcadores `group_id_end=N` (solo ese campo) con entradas
//!   `permname=… permdesc=… permid=…`; [`permission_categories`] los segmenta.
//!
//! # Validación de identificadores (hallazgo 5 del review de robustez)
//!
//! [`CommandBuilder`] valida que nombres de comando, claves de `arg` y
//! flags sean `[A-Za-z0-9_]+` no vacío (el nombre de comando VACÍO es
//! válido: es el idiom de las entradas de lote). Ante un identificador
//! inválido la firma NO cambia (la dependen las fases siguientes): se
//! registra con `tracing::error!` y el elemento se DESCARTA — defensa en
//! profundidad. Las claves de primera parte son constantes (`"sgid"`,
//! `"channel_name"`, …), así que en la práctica nunca dispara; un intento
//! de inyección futuro queda logueado y tirado en vez de colarse al cable,
//! donde una clave con espacios trocearía la línea en tokens extra.

use std::fmt;

use tracing::error;

/// Errores del códec. Es el error propio de este módulo: no depende de
/// `crate::error` (tarea 1.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// Secuencia `\x` desconocida en [`unescape_value`]. `position` es el
    /// índice de byte de la barra invertida que abre el escape.
    UnknownEscape { position: usize },
    /// Token estructuralmente inválido en [`parse_command`]: clave vacía
    /// (token que empieza por `=`) o parte sin tokens (`||` o `|` final,
    /// con `token` vacío). `part` es el índice de la parte (0-based).
    MalformedToken { part: usize, token: String },
    /// Campo numérico no parseable (p. ej. [`parse_permid`]).
    InvalidNumber { field: String, raw: String },
    /// Línea sin tokens: no hay nombre de comando ni campos.
    EmptyLine,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::UnknownEscape { position } => {
                write!(f, "escape desconocido en la posición de byte {position}")
            }
            CodecError::MalformedToken { part, token } => {
                write!(f, "token malformado `{token}` en la parte {part}")
            }
            CodecError::InvalidNumber { field, raw } => {
                write!(f, "número inválido en `{field}`: `{raw}`")
            }
            CodecError::EmptyLine => write!(f, "línea de comando vacía"),
        }
    }
}

impl std::error::Error for CodecError {}

/// Tabla de escapes TS3 completa: (carácter real, secuencia en el cable).
const ESCAPE_TABLE: &[(char, char)] = &[
    ('\\', '\\'),
    (' ', 's'),
    ('|', 'p'),
    ('/', '/'),
    ('\x07', 'a'),
    ('\x08', 'b'),
    ('\x0c', 'f'),
    ('\n', 'n'),
    ('\r', 'r'),
    ('\t', 't'),
    ('\x0b', 'v'),
];

/// Código de escape TS3 para un carácter real, si lo trae la tabla.
fn escape_code(c: char) -> Option<char> {
    ESCAPE_TABLE
        .iter()
        .find(|(real, _)| *real == c)
        .map(|(_, code)| *code)
}

/// Escapa un valor con la tabla completa de TS3.
///
/// Emite el conjunto mínimo necesario: barra invertida, espacio, `|`, `/` y
/// los caracteres de control con escape en la tabla (`\a \b \f \n \r \t \v`).
/// Todo lo demás (UTF-8, emojis, `=`, U+0332…) viaja crudo, igual que en el
/// protocolo real. Con esta tabla `unescape_value(escape_value(v)) == v`
/// para todo `v`.
#[must_use]
pub fn escape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match escape_code(c) {
            Some(code) => {
                out.push('\\');
                out.push(code);
            }
            None => out.push(c),
        }
    }
    out
}

/// Invierte [`escape_value`].
///
/// Un escape desconocido (o una `\` final sin carácter) devuelve
/// [`CodecError::UnknownEscape`] con el índice de byte de la barra.
///
/// ```
/// # use bed_conn::codec::unescape_value;
/// assert_eq!(unescape_value("Hola\\smundo\\spor\\s\\p").unwrap(), "Hola mundo por |");
/// ```
pub fn unescape_value(value: &str) -> Result<String, CodecError> {
    let mut out = String::with_capacity(value.len());
    let mut it = value.char_indices();
    while let Some((pos, c)) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let seq = it.next().map(|(_, c)| c);
        let decoded = match seq {
            None => return Err(CodecError::UnknownEscape { position: pos }),
            Some(e) => match ESCAPE_TABLE.iter().find(|(_, code)| *code == e) {
                Some((real, _)) => *real,
                None => return Err(CodecError::UnknownEscape { position: pos }),
            },
        };
        out.push(decoded);
    }
    Ok(out)
}

/// Una parte de línea: los campos `clave=valor` (valor ya desescapado) y los
/// flags `-flag` (con el `-` inicial, tal como viajan).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Part {
    pub fields: Vec<(String, String)>,
    pub flags: Vec<String>,
}

impl Part {
    /// Primer valor asociado a `key`, si la parte lo trae.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

/// Línea parseada: nombre de comando + partes separadas por `|`.
///
/// `name` queda vacío cuando la línea es una respuesta de solo campos
/// (`permid=92`, `version=1.5.6 …`); los campos siguen accesibles en `parts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCommand {
    pub name: String,
    pub parts: Vec<Part>,
}

/// Parsea una línea del protocolo (sin terminadores ni `error` final aparte:
/// cada línea se parsea por separado).
///
/// Reglas (ver docs del módulo): trocea por `|` crudo, cada parte por espacio
/// crudo; token que empieza por `-` es flag; si no, se trocea en el PRIMER
/// `=` y el valor se desescapa; token sin `=` es clave con valor vacío; el
/// primer token de la primera parte es el nombre salvo que contenga `=` o
/// empiece por `-`. Valor vacío tras `=` es válido.
///
/// # Errors
///
/// Devuelve [`CodecError::MalformedToken`] para claves vacías o partes sin
/// tokens, [`CodecError::UnknownEscape`] si un valor trae escapes inválidos y
/// [`CodecError::EmptyLine`] si la línea no tiene tokens.
pub fn parse_command(line: &str) -> Result<ParsedCommand, CodecError> {
    let raw_parts: Vec<&str> = line.split('|').collect();
    let mut parts = Vec::with_capacity(raw_parts.len());
    let mut name = String::new();

    for (idx, raw) in raw_parts.iter().enumerate() {
        let mut tokens = raw.split(' ').filter(|t| !t.is_empty());
        let first = tokens.next();
        let Some(first) = first else {
            if idx == 0 {
                return Err(CodecError::EmptyLine);
            }
            return Err(CodecError::MalformedToken {
                part: idx,
                token: String::new(),
            });
        };

        let mut fields = Vec::new();
        let mut flags = Vec::new();
        if idx == 0 && !first.contains('=') && !first.starts_with('-') {
            // Nombre de comando: se consume y no se guarda como campo.
            name = unescape_value(first)?;
        } else {
            push_token(first, idx, &mut fields, &mut flags)?;
        }
        for token in tokens {
            push_token(token, idx, &mut fields, &mut flags)?;
        }
        parts.push(Part { fields, flags });
    }

    Ok(ParsedCommand { name, parts })
}

/// Clasifica un token como flag o campo y lo agrega a su lista.
fn push_token(
    token: &str,
    part: usize,
    fields: &mut Vec<(String, String)>,
    flags: &mut Vec<String>,
) -> Result<(), CodecError> {
    if token.starts_with('-') {
        flags.push(token.to_string());
        return Ok(());
    }
    match token.split_once('=') {
        Some((key, value)) => {
            if key.is_empty() {
                return Err(CodecError::MalformedToken {
                    part,
                    token: token.to_string(),
                });
            }
            // La clave es un identificador del protocolo: no se desescapa.
            fields.push((key.to_string(), unescape_value(value)?));
        }
        // Clave sin `=`: el servidor envía así los campos vacíos.
        None => fields.push((token.to_string(), String::new())),
    }
    Ok(())
}

/// Constructor de líneas de comando para ENVIAR (lo consume la tarea 1.3).
///
/// Los valores se escapean con [`escape_value`]; como la tabla cubre todo
/// carácter problemático, cualquier `&str` es representable y no hay camino
/// de error. El nombre de comando no se escapea: debe ser un identificador
/// del protocolo (`servergroupaddperm`, …). Campos y flags se emiten en el
/// orden de inserción (el servidor acepta cualquier orden).
///
/// ```
/// # use bed_conn::codec::CommandBuilder;
/// let line = CommandBuilder::new("channeladdperm")
///     .arg("cid", "6")
///     .arg("permsid", "i_channel_needed_join_power")
///     .arg("permvalue", "10")
///     .return_code(9)
///     .to_line();
/// assert_eq!(line, "channeladdperm cid=6 permsid=i_channel_needed_join_power permvalue=10 return_code=9");
/// ```
///
/// Comandos multi-parte (lotes con `|`, p. ej. `servergroupaddperm` con 10
/// permisos): los argumentos comunes van en la parte activa y [`CommandBuilder::batch`]
/// fusiona la primera entrada con ella (así viaja en el cable:
/// `cmd sgid=43 permsid=A…|permsid=B…|permsid=C…`).
///
/// ```
/// # use bed_conn::codec::CommandBuilder;
/// let entries = ["b_playlist_create", "b_video_screen"].map(|permsid| {
///     CommandBuilder::new("")
///         .arg("permsid", permsid)
///         .arg("permvalue", "1")
///         .flag("permskip")
/// });
/// let line = CommandBuilder::new("servergroupaddperm")
///     .arg("sgid", "43")
///     .batch(entries)
///     .to_line();
/// assert_eq!(
///     line,
///     "servergroupaddperm sgid=43 permsid=b_playlist_create permvalue=1 -permskip|permsid=b_video_screen permvalue=1 -permskip"
/// );
/// ```
#[derive(Clone, Debug)]
pub struct CommandBuilder {
    /// Nombre de comando (identificador; no se escapa).
    name: String,
    /// Partes ya cerradas (todas menos la última).
    parts: Vec<PartBuf>,
    /// Parte activa: recibe `.arg`/`.flag` hasta que se cierra otra parte.
    current: PartBuf,
}

/// Elemento de parte en construcción (el valor se escapa en `to_line`).
#[derive(Clone, Debug)]
enum BuilderItem {
    /// Campo `key=value`.
    Field(String, String),
    /// Flag `-name`.
    Flag(String),
}

/// Parte en construcción, con el orden de inserción de campos y flags.
#[derive(Clone, Debug, Default)]
struct PartBuf {
    items: Vec<BuilderItem>,
}

impl CommandBuilder {
    /// Nuevo comando con ese nombre. Un nombre inválido (que no sea
    /// `[A-Za-z0-9_]+`) se descarta con `error!` y queda VACÍO — el idiom de
    /// entrada de lote (ver la sección de validación del módulo).
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        if !is_valid_command_name(&name) {
            error!(name = %name, "nombre de comando inválido: se descarta (defensa hallazgo 5)");
            return Self {
                name: String::new(),
                parts: Vec::new(),
                current: PartBuf::default(),
            };
        }
        Self {
            name,
            parts: Vec::new(),
            current: PartBuf::default(),
        }
    }

    /// Agrega `key=escape(value)` a la parte activa. El valor vacío se envía
    /// como `key=` (el servidor lo interpreta igual que `key` a secas).
    /// Una clave inválida (que no sea `[A-Za-z0-9_]+`) se descarta con
    /// `error!` (ver la sección de validación del módulo).
    pub fn arg(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        let key = key.into();
        if !is_valid_identifier(&key) {
            error!(key = %key, "clave de argumento inválida: se descarta (defensa hallazgo 5)");
            return self;
        }
        self.current
            .items
            .push(BuilderItem::Field(key, value.to_string()));
        self
    }

    /// Agrega un flag a la parte activa. Se normaliza añadiendo el `-`
    /// inicial si falta (`flag("permsid")` y `flag("-permsid")` equivalen);
    /// un flag inválido se descarta con `error!` (ver la validación del
    /// módulo).
    pub fn flag(mut self, name: impl Into<String>) -> Self {
        let name = name.into();
        // Se normaliza el `-` inicial antes de validar.
        let bare = name.strip_prefix('-').unwrap_or(&name);
        if !is_valid_identifier(bare) {
            error!(flag = %name, "flag inválido: se descarta (defensa hallazgo 5)");
            return self;
        }
        self.current
            .items
            .push(BuilderItem::Flag(format!("-{bare}")));
        self
    }

    /// Fija el `return_code=N` con el que la tarea 1.3 correlaciona la línea
    /// `error` de respuesta.
    pub fn return_code(self, code: u32) -> Self {
        self.arg("return_code", code)
    }

    /// Agrega un lote de partes (comandos multi-entrada con `|`).
    ///
    /// La primera parte del lote se FUSIONA con la parte activa (los
    /// argumentos comunes comparten parte con la primera entrada, como en el
    /// cable); cada una de las restantes abre una parte nueva. De cada builder
    /// de `others` solo se usa su contenido (`arg`/`flag`); su nombre y sus
    /// partes previas se aplanan en orden si los trae.
    pub fn batch(mut self, others: impl IntoIterator<Item = CommandBuilder>) -> Self {
        let mut merged_first = false;
        for other in others {
            let mut chain = other.parts;
            chain.push(other.current);
            for part in chain {
                if merged_first {
                    let closed = std::mem::take(&mut self.current);
                    self.parts.push(closed);
                    self.current = part;
                } else {
                    // La primera entrada comparte parte con los args comunes.
                    self.current.items.extend(part.items);
                    merged_first = true;
                }
            }
        }
        self
    }

    /// Serializa la línea final (sin terminador): nombre + partes unidas con
    /// `|` (la primera además con un espacio tras el nombre). Las partes
    /// renderizadas vacías (builder sin `arg`/`flag`) no dejan `|` sueltos.
    #[must_use]
    pub fn to_line(&self) -> String {
        let rendered = |part: &PartBuf| -> String {
            part.items
                .iter()
                .map(|item| match item {
                    BuilderItem::Field(key, value) => format!("{key}={}", escape_value(value)),
                    BuilderItem::Flag(flag) => flag.clone(),
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut line = self.name.clone();
        let mut wrote_part = false;
        for part in self.parts.iter().chain(std::iter::once(&self.current)) {
            let text = rendered(part);
            if text.is_empty() {
                continue;
            }
            if !wrote_part {
                if !line.is_empty() {
                    line.push(' ');
                }
                wrote_part = true;
            } else {
                line.push('|');
            }
            line.push_str(&text);
        }
        line
    }
}

/// ¿Identificador de protocolo válido (hallazgo 5)? `[A-Za-z0-9_]+` no
/// vacío: lo que un nombre de comando, una clave de `arg` o un flag pueden
/// llevar sin romper la estructura de la línea (una clave con espacio o `=`
/// trocearía la línea en tokens extra — el vector de inyección).
fn is_valid_identifier(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Nombre de comando válido (hallazgo 5): identificador, o VACÍO — el idiom
/// de las entradas de lote construye `CommandBuilder::new("")`.
fn is_valid_command_name(name: &str) -> bool {
    name.is_empty() || is_valid_identifier(name)
}

/// Separa un `permid` crudo en `(id, is_grant)` quitando el bit 15 (`0x8000`).
///
/// Acepta el valor con el bit (p. ej. `32790` → `(22, true)`, mitad "grant"
/// del permiso 22) o decimal plano (`22` → `(22, false)`).
///
/// # Errors
///
/// [`CodecError::InvalidNumber`] si `raw` no es un `u32` decimal.
pub fn parse_permid(raw: &str) -> Result<(u32, bool), CodecError> {
    let value = raw.parse::<u32>().map_err(|_| CodecError::InvalidNumber {
        field: "permid".to_string(),
        raw: raw.to_string(),
    })?;
    Ok((value & !0x8000, value & 0x8000 != 0))
}

/// Una entrada de permiso extraída de una [`Part`] (la consume la Fase 2).
///
/// Todos los campos son opcionales porque el cable trae subconjuntos:
/// `permissionlist` trae `permname+permdesc+permid`, los `*permlist` trae
/// `permsid` o `permid` + `permvalue/permnegated/permskip`, y `permoverview`
/// usa claves cortas (`p=`, `v=`, `n=`, `s=`) que aquí no se mapean.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermLine {
    /// Id sin el bit de grant (`None` si no vino `permid` o no era numérico;
    /// los callers lo resuelven por nombre contra el permissionlist en vivo).
    pub id: Option<u32>,
    /// Mitad "grant" del par (bit `0x8000` del `permid` crudo).
    pub is_grant: bool,
    /// Valor de `permsid`, ya desescapado (los `_ts3` conservan el U+0332).
    pub name: Option<String>,
    /// Valor de `permvalue` parseado a `i64`.
    pub value: Option<i64>,
    /// `permvalue` crudo, por si el caller necesita la representación exacta.
    pub value_raw: Option<String>,
    /// `permnegated` ("0"/"1").
    pub negated: Option<bool>,
    /// `permskip` ("0"/"1").
    pub skip: Option<bool>,
}

impl PermLine {
    /// Extrae los campos de permiso de una parte. Los campos se buscan por
    /// su primera aparición; `permid` no numérico deja `id: None` (sin
    /// fallar: la entrada puede seguir siendo resoluble por nombre). El
    /// nombre puede llegar como `permsid` (los `*permlist` con `-permsid`)
    /// o como `permname` (`permissionlist`).
    #[must_use]
    pub fn from_part(part: &Part) -> PermLine {
        let parsed_id = part.get("permid").and_then(|raw| parse_permid(raw).ok());
        PermLine {
            id: parsed_id.as_ref().map(|(id, _)| *id),
            is_grant: parsed_id.is_some_and(|(_, is_grant)| is_grant),
            name: part
                .get("permsid")
                .or_else(|| part.get("permname"))
                .map(str::to_string),
            value_raw: part.get("permvalue").map(str::to_string),
            value: part.get("permvalue").and_then(|raw| raw.parse().ok()),
            negated: part.get("permnegated").and_then(bool_field),
            skip: part.get("permskip").and_then(bool_field),
        }
    }

    /// La entrada es identificable: trae `permid` o `permsid`.
    #[must_use]
    pub fn is_identified(&self) -> bool {
        self.id.is_some() || self.name.is_some()
    }
}

/// Parsea un campo booleano del cable ("0"/"1"); otros valores → `None`.
fn bool_field(raw: &str) -> Option<bool> {
    match raw {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// Categoría de `notifypermissionlist`: todas las entradas entre dos
/// marcadores `group_id_end`, con el valor del marcador como id de fin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionCategory {
    /// Valor de `group_id_end` que cierra la categoría (los ids de sus
    /// entradas caen en el rango `(fin_anterior, id_end]`).
    pub id_end: u32,
    /// Entradas asignadas a la categoría (en orden de llegada).
    pub perms: Vec<PermLine>,
}

/// Segmenta las partes de un `notifypermissionlist` en categorías.
///
/// Formato real (fixtures `permissionlist_chunk*.txt`): UN comando cuyas
/// parts son marcadores `group_id_end=N` (parte con únicamente ese campo) y
/// entradas de permiso interleadas. Asignación:
///
/// - entrada con `permid` → primera categoría cuyo `id_end >= id`;
///   si supera el último marcador va a la última categoría (no se pierde nada);
/// - entrada solo con `permsid` → categoría de la entrada previa (posicional;
///   la primera si no hay previa).
///
/// Con duplicados reales del marcador (TeaSpeak 1.5.6 repite `group_id_end=21`)
/// la primera copia recibe las entradas y la segunda queda vacía. Si no hay
/// marcadores, todo va a una categoría degenerada con `id_end: 0`.
#[must_use]
pub fn permission_categories(parts: &[Part]) -> Vec<PermissionCategory> {
    let boundary_value = |part: &Part| -> Option<u32> {
        if part.flags.is_empty() && part.fields.len() == 1 && part.fields[0].0 == "group_id_end" {
            part.fields[0].1.parse().ok()
        } else {
            None
        }
    };

    let boundaries: Vec<u32> = parts.iter().filter_map(boundary_value).collect();
    if boundaries.is_empty() {
        return vec![PermissionCategory {
            id_end: 0,
            perms: parts.iter().map(PermLine::from_part).collect(),
        }];
    }

    let mut categories: Vec<PermissionCategory> = boundaries
        .iter()
        .map(|&id_end| PermissionCategory {
            id_end,
            perms: Vec::new(),
        })
        .collect();
    let mut current = 0usize;
    for part in parts.iter().filter(|p| boundary_value(p).is_none()) {
        let line = PermLine::from_part(part);
        if let Some(id) = line.id {
            current = boundaries
                .iter()
                .position(|&end| end >= id)
                .unwrap_or(categories.len() - 1);
        }
        categories[current].perms.push(line);
    }
    categories
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn escape_table_both_ways() {
        for (real, code) in ESCAPE_TABLE {
            let wire = format!("\\{code}");
            assert_eq!(escape_value(&real.to_string()), wire, "escape de {real:?}");
            assert_eq!(
                unescape_value(&wire).unwrap(),
                real.to_string(),
                "unescape de {wire}"
            );
        }
    }

    #[test]
    fn escape_is_minimal() {
        // Los caracteres sin escape en la tabla viajan crudos.
        for plain in [
            "abc",
            "clave=con=igual",
            "ñ",
            "😀",
            "[cspacer01]┏╋┓",
            "b_c\u{332}x",
        ] {
            assert_eq!(escape_value(plain), plain);
        }
    }

    #[test]
    fn escape_composes() {
        assert_eq!(
            escape_value("hola mundo|pipe/slash\\back"),
            "hola\\smundo\\ppipe\\/slash\\\\back"
        );
        assert_eq!(escape_value(""), "");
        // El `\s` LITERAL de entrada se escapa la barra, no se reinterpreta.
        assert_eq!(escape_value("x\\sy"), "x\\\\sy");
        assert_eq!(unescape_value("x\\\\sy").unwrap(), "x\\sy");
    }

    #[test]
    fn unescape_unknown_escape_positions() {
        assert_eq!(
            unescape_value("\\q").unwrap_err(),
            CodecError::UnknownEscape { position: 0 }
        );
        assert_eq!(
            unescape_value("ab\\q").unwrap_err(),
            CodecError::UnknownEscape { position: 2 }
        );
        // Barra final sin carácter: escape incompleto.
        assert_eq!(
            unescape_value("ab\\").unwrap_err(),
            CodecError::UnknownEscape { position: 2 }
        );
        assert_eq!(unescape_value("v\u{0332}").unwrap(), "v\u{0332}");
        assert_eq!(unescape_value("").unwrap(), "");
    }

    #[test]
    fn parse_simple_and_reply_without_name() {
        let cmd = parse_command("servergrouplist").unwrap();
        assert_eq!(cmd.name, "servergrouplist");
        assert_eq!(cmd.parts.len(), 1);
        assert!(cmd.parts[0].fields.is_empty() && cmd.parts[0].flags.is_empty());

        // Respuesta de solo campos: sin nombre, todo en fields.
        let reply =
            parse_command("permsid=b_channel_create_temporary permid=92 permvalue=1").unwrap();
        assert_eq!(reply.name, "");
        assert_eq!(
            reply.parts[0].get("permsid"),
            Some("b_channel_create_temporary")
        );
        assert_eq!(reply.parts[0].get("permid"), Some("92"));

        let version = parse_command("version=1.5.6 build=1622030009 platform=Linux").unwrap();
        assert_eq!(version.name, "");
        assert_eq!(version.parts[0].get("version"), Some("1.5.6"));
        assert_eq!(version.parts[0].get("build"), Some("1622030009"));
    }

    #[test]
    fn parse_splits_at_first_equals() {
        // El `=` nunca se escapa en TS3: el valor viaja crudo y el troceo es
        // siempre en el PRIMER `=`, así que valores con `=` sobreviven.
        assert_eq!(escape_value("v=w=x"), "v=w=x");
        let cmd = parse_command("cmd key=v=w=x").unwrap();
        assert_eq!(cmd.parts[0].get("key"), Some("v=w=x"));
    }

    #[test]
    fn parse_flags_and_empty_and_bare_keys() {
        let cmd = parse_command("channelpermlist cid=6 -permsid").unwrap();
        assert_eq!(cmd.name, "channelpermlist");
        assert_eq!(cmd.parts[0].flags, ["-permsid"]);
        assert_eq!(cmd.parts[0].get("cid"), Some("6"));

        // Valor vacío tras `=` y clave a secas: ambos son valor vacío.
        let cmd =
            parse_command("channellist cid=1 channel_topic channel_codec=4 channel_name_phonetic")
                .unwrap();
        assert_eq!(cmd.parts[0].get("channel_topic"), Some(""));
        assert_eq!(cmd.parts[0].get("channel_name_phonetic"), Some(""));
        assert_eq!(cmd.parts[0].get("channel_codec"), Some("4"));
    }

    #[test]
    fn parse_multi_part_and_unicode_values() {
        let cmd = parse_command(
            "notifyservergroupsbyclientid name=Server\\sAdmin sgid=9 cldbid=4|name=[mcp-test]\\sgrp\\srenamed sgid=43 cldbid=4",
        )
        .unwrap();
        assert_eq!(cmd.name, "notifyservergroupsbyclientid");
        assert_eq!(cmd.parts.len(), 2);
        assert_eq!(cmd.parts[0].get("name"), Some("Server Admin"));
        assert_eq!(cmd.parts[1].get("name"), Some("[mcp-test] grp renamed"));

        let uni = parse_command("channellist cid=1 channel_name=[cspacer01]┏╋━━━╋┓").unwrap();
        assert_eq!(uni.parts[0].get("channel_name"), Some("[cspacer01]┏╋━━━╋┓"));

        let pipe_value = parse_command("cmd path=a\\/b\\sp\\p").unwrap();
        assert_eq!(pipe_value.parts[0].get("path"), Some("a/b p|"));
    }

    #[test]
    fn parse_malformed_tokens() {
        // Clave vacía (token que empieza por `=`).
        assert_eq!(
            parse_command("cmd a=1 =x").unwrap_err(),
            CodecError::MalformedToken {
                part: 0,
                token: "=x".to_string()
            }
        );
        // Parte vacía entre `|`.
        assert_eq!(
            parse_command("cmd a=1||b=2").unwrap_err(),
            CodecError::MalformedToken {
                part: 1,
                token: String::new()
            }
        );
        // `|` final deja una parte vacía.
        assert_eq!(
            parse_command("cmd a=1|").unwrap_err(),
            CodecError::MalformedToken {
                part: 1,
                token: String::new()
            }
        );
        // Línea sin tokens.
        assert_eq!(parse_command("   ").unwrap_err(), CodecError::EmptyLine);
        // El escape desconocido de un valor se propaga; `position` es el
        // índice de la barra DENTRO del valor ("x\y" → byte 1).
        assert_eq!(
            parse_command("cmd a=x\\y").unwrap_err(),
            CodecError::UnknownEscape { position: 1 }
        );
    }

    #[test]
    fn parse_permid_grant_bit() {
        assert_eq!(parse_permid("22"), Ok((22, false)));
        assert_eq!(parse_permid("83"), Ok((83, false)));
        assert_eq!(parse_permid("32790"), Ok((22, true)));
        assert_eq!(parse_permid("32860"), Ok((92, true)));
        assert_eq!(parse_permid("0"), Ok((0, false)));
        assert_eq!(parse_permid("65535"), Ok((32_767, true)));
        assert!(
            matches!(parse_permid("abc"), Err(CodecError::InvalidNumber { field, .. }) if field == "permid")
        );
        assert!(parse_permid("-1").is_err());
    }

    #[test]
    fn perm_line_from_part_variants() {
        // Estilo -permsid (fixtures *permlist).
        let (_, part) = parts_of(
            "notifychannelpermlist cid=6 permsid=i_channel_needed_join_power permvalue=10 permnegated=0 permskip=0",
        );
        let line = PermLine::from_part(&part);
        assert_eq!(line.id, None);
        assert!(!line.is_grant);
        assert_eq!(line.name.as_deref(), Some("i_channel_needed_join_power"));
        assert_eq!(line.value, Some(10));
        assert_eq!(line.value_raw.as_deref(), Some("10"));
        assert_eq!(line.negated, Some(false));
        assert_eq!(line.skip, Some(false));
        assert!(line.is_identified());

        // Estilo permid con bit de grant.
        let (_, part) = parts_of("notifyclientpermlist cldbid=4 permid=32860 permvalue=-1");
        let line = PermLine::from_part(&part);
        assert_eq!(line.id, Some(92));
        assert!(line.is_grant);
        assert_eq!(line.name, None);
        assert_eq!(line.value, Some(-1));
        assert_eq!(line.value_raw.as_deref(), Some("-1"));
        assert_eq!(line.negated, None);
        assert_eq!(line.skip, None);

        // permid no numérico: id None pero sin error; y entrada sin nada.
        let (_, part) = parts_of("notifyx permid=zzz");
        assert_eq!(PermLine::from_part(&part).id, None);
        let (_, part) = parts_of("notifyx sgid=1");
        assert!(!PermLine::from_part(&part).is_identified());
    }

    #[test]
    fn permission_categories_segments_boundaries() {
        let (cmd, _) = parts_of(
            "notifypermissionlist group_id_end=5|permname=aa permid=2|permname=bb permid=7|group_id_end=10|permname=cc permid=8|permname=dd|permname=ee permid=99",
        );
        let cats = permission_categories(&cmd.parts);
        assert_eq!(cats.len(), 2);
        assert_eq!(cats[0].id_end, 5);
        // id 2 → primera categoría (2 <= 5); id 7 y 8 → la de fin 10.
        assert_eq!(
            cats[0]
                .perms
                .iter()
                .map(|p| p.name.as_deref())
                .collect::<Vec<_>>(),
            [Some("aa")]
        );
        assert_eq!(cats[1].id_end, 10);
        assert_eq!(
            cats[1]
                .perms
                .iter()
                .map(|p| p.name.as_deref())
                .collect::<Vec<_>>(),
            [Some("bb"), Some("cc"), Some("dd"), Some("ee")]
        );
        // dd (sin permid) hereda la categoría de cc (posicional); ee (99 > 10)
        // cae en la última y no se pierde.
        assert_eq!(cats.iter().map(|c| c.perms.len()).sum::<usize>(), 5);
    }

    #[test]
    fn permission_categories_without_boundaries_is_degenerate() {
        let (cmd, _) = parts_of("notifypermissionlist permname=aa permid=1|permname=bb permid=2");
        let cats = permission_categories(&cmd.parts);
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].id_end, 0);
        assert_eq!(cats[0].perms.len(), 2);
    }

    #[test]
    fn builder_single_part_line() {
        let line = CommandBuilder::new("channelpermlist")
            .arg("cid", "6")
            .flag("-permsid")
            .return_code(11)
            .to_line();
        assert_eq!(line, "channelpermlist cid=6 -permsid return_code=11");
        // Solo nombre.
        assert_eq!(
            CommandBuilder::new("servergrouplist").to_line(),
            "servergrouplist"
        );
        // Valores que necesitan escape completo.
        let line = CommandBuilder::new("clientupdate")
            .arg("client_nickname", "Bot Editor | [test]\\x")
            .to_line();
        assert_eq!(
            line,
            "clientupdate client_nickname=Bot\\sEditor\\s\\p\\s[test]\\\\x"
        );
    }

    #[test]
    fn builder_batch_matches_wire() {
        let entries = (0..3).map(|i| {
            CommandBuilder::new("")
                .arg("permsid", format!("perm{i}"))
                .arg("permvalue", "1")
                .arg("permnegated", "0")
                .arg("permskip", "0")
        });
        let line = CommandBuilder::new("servergroupaddperm")
            .arg("sgid", "43")
            .batch(entries)
            .to_line();
        assert_eq!(
            line,
            "servergroupaddperm sgid=43 permsid=perm0 permvalue=1 permnegated=0 permskip=0\
             |permsid=perm1 permvalue=1 permnegated=0 permskip=0\
             |permsid=perm2 permvalue=1 permnegated=0 permskip=0"
        );
        let cmd = parse_command(&line).unwrap();
        assert_eq!(cmd.parts.len(), 3);
        assert_eq!(cmd.parts[0].get("sgid"), Some("43"));
        assert_eq!(cmd.parts[2].get("permsid"), Some("perm2"));
    }

    #[test]
    fn builder_descarta_identificadores_invalidos() {
        // Hallazgo 5 (defensa en profundidad): una clave con espacio o `=`
        // trocearía la línea en tokens extra (vector de inyección) → se
        // DESCARTA y solo queda lo válido. (El error! se comprueba de forma
        // conductual: la línea construida no contiene lo colado.)
        let line = CommandBuilder::new("cmd")
            .arg("clave mala", "v")
            .arg("ok_clave", "1")
            .arg("otr=a", "2")
            .flag("flag malo")
            .flag("okflag")
            .flag("-okflag2")
            .to_line();
        assert_eq!(line, "cmd ok_clave=1 -okflag -okflag2");
        // El nombre de comando inválido se descarta: queda el idiom de lote
        // (sin nombre) y solo sus argumentos.
        let line = CommandBuilder::new("nombre malo").arg("k", "v").to_line();
        assert_eq!(line, "k=v");
        // Flags dobles (`--x`) y no-ASCII también caen.
        let line = CommandBuilder::new("cmd").flag("--x").flag("ñ").to_line();
        assert_eq!(line, "cmd");
    }

    #[test]
    fn is_valid_identifier_rechaza_lo_que_rompe_la_linea() {
        for good in ["cmd", "channel_name", "_x", "A9", "permsid"] {
            assert!(is_valid_identifier(good), "{good} debe ser válido");
        }
        for bad in [
            "", "a b", "a=b", "a|b", "a/b", "a\\b", "ñ", "a\nb", "-a", "a-b",
        ] {
            assert!(!is_valid_identifier(bad), "{bad} debe ser inválido");
        }
        // El nombre de comando admite además el vacío (idiom de lote).
        assert!(is_valid_command_name(""));
        assert!(is_valid_command_name("servergrouplist"));
        assert!(!is_valid_command_name("nombre malo"));
    }

    /// Parsea una línea y devuelve el comando con su primera parte separada.
    fn parts_of(line: &str) -> (ParsedCommand, Part) {
        let cmd = parse_command(line).unwrap();
        let part = cmd.parts[0].clone();
        (cmd, part)
    }

    proptest! {
        /// escape → unescape es la identidad para cualquier &str: unicode,
        /// emojis, controles, vacío y cadenas grandes incluidas.
        #[test]
        fn prop_escape_roundtrip(s in any::<String>()) {
            prop_assert_eq!(unescape_value(&escape_value(&s)).unwrap(), s);
        }

        /// parse_command(builder.to_line()) reconstruye nombre, args y flags.
        #[test]
        fn prop_builder_roundtrip(
            name in "[a-z][a-z0-9_]{0,15}",
            args in proptest::collection::vec(("[a-z][a-z0-9_]{0,10}", any::<String>()), 0..8),
            flags in proptest::collection::vec("[a-z][a-z0-9_]{0,10}", 0..4),
        ) {
            let mut builder = CommandBuilder::new(&name);
            for (key, value) in &args {
                builder = builder.arg(key, value);
            }
            for flag in &flags {
                builder = builder.flag(flag);
            }
            let cmd = parse_command(&builder.to_line()).unwrap();
            prop_assert_eq!(&cmd.name, &name);
            prop_assert_eq!(cmd.parts.len(), 1);
            prop_assert_eq!(&cmd.parts[0].fields, &args);
            let expected_flags: Vec<String> = flags.iter().map(|f| format!("-{f}")).collect();
            prop_assert_eq!(&cmd.parts[0].flags, &expected_flags);
        }

        /// Ídem para lotes multi-parte: la primera entrada comparte parte con
        /// los argumentos comunes, el resto abre partes nuevas. Cada entrada
        /// del lote lleva al menos un argumento (como en el cable: siempre
        /// hay `permsid`).
        #[test]
        fn prop_builder_batch_roundtrip(
            name in "[a-z][a-z0-9_]{0,15}",
            common in proptest::collection::vec(("[a-z][a-z0-9_]{0,10}", "[a-z0-9_]{0,20}"), 0..3),
            batch in proptest::collection::vec(
                proptest::collection::vec(("[a-z][a-z0-9_]{0,10}", "[a-z0-9_]{0,20}"), 1..4),
                1..5,
            ),
        ) {
            let mut builder = CommandBuilder::new(&name);
            for (key, value) in &common {
                builder = builder.arg(key, value);
            }
            builder = builder.batch(batch.iter().map(|part| {
                let mut entry = CommandBuilder::new("");
                for (key, value) in part {
                    entry = entry.arg(key, value);
                }
                entry
            }));
            let cmd = parse_command(&builder.to_line()).unwrap();
            prop_assert_eq!(&cmd.name, &name);
            prop_assert_eq!(cmd.parts.len(), batch.len());
            let mut expected_first = common.clone();
            expected_first.extend(batch[0].clone());
            prop_assert_eq!(&cmd.parts[0].fields, &expected_first);
            for (parsed, expected) in cmd.parts[1..].iter().zip(batch[1..].iter()) {
                prop_assert_eq!(&parsed.fields, expected);
            }
        }
    }

    #[test]
    fn escape_roundtrip_8k() {
        let motif = "a\\b c|d/e\u{7}\u{8}\u{c}\n\r\t\u{b}ñ😀\u{332}";
        let big: String = motif.repeat(8192 / motif.chars().count() + 1);
        assert!(big.len() >= 8192);
        // escape → unescape es identidad incluso con barras literales y
        // controles en el motivo.
        assert_eq!(unescape_value(&escape_value(&big)).unwrap(), big);
        // Sin escapes de ida, unescape es identidad mientras el texto no
        // contenga `\x` interpretable (aquí quitamos la barra del motivo).
        let plain = motif.replace('\\', "");
        assert_eq!(unescape_value(&plain).unwrap(), plain);
    }
}
