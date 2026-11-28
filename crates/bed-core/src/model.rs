//! Modelos de dominio del Bot Edicion (tarea 2.1 del plan).
//!
//! CONGELADO por el orquestador: es el contrato entre las tareas paralelas de
//! la Fase 2 (api/fake, catálogo, guards, explain). Cambios solo vía orquestador.

use serde::{Deserialize, Serialize};

/// Tipo de grupo: de servidor (rangos) o de canal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupKind {
    Server,
    Channel,
}

/// Los 5 niveles de permisos de TS3/TeaSpeak.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermTarget {
    /// Nivel 1: grupos de servidor (rangos).
    ServerGroup { sgid: u32 },
    /// Nivel 2: permisos directos de cliente (sobre todo el servidor).
    Client { cldbid: u32 },
    /// Nivel 3: permisos del canal.
    Channel { cid: u32 },
    /// Nivel 4: grupos de canal.
    ChannelGroup { cgid: u32 },
    /// Nivel 5: permisos de cliente dentro de un canal.
    ChannelClient { cid: u32, cldbid: u32 },
}

/// Valor de un permiso: booleano (0/1) o entero (poderes y límites).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PermValue {
    Bool(bool),
    Int(i64),
}

impl PermValue {
    /// Valor crudo tal como viaja por el protocolo (bool → 0/1).
    pub fn raw(&self) -> i64 {
        match *self {
            PermValue::Bool(b) => b as i64,
            PermValue::Int(v) => v,
        }
    }

    /// Interpreta un valor crudo del protocolo según el tipo del permiso.
    pub fn from_raw(raw: i64, is_bool: bool) -> PermValue {
        if is_bool {
            PermValue::Bool(raw != 0)
        } else {
            PermValue::Int(raw)
        }
    }
}

/// Una entrada de permiso tal como se lee o escribe en un destino.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermEntry {
    /// Nombre normalizado (permsid, sin U+0332 — decisión D6: escribir por nombre).
    pub name: String,
    /// Id numérico si el servidor lo devolvió (informativo; los ids cambian
    /// entre versiones, p. ej. b_group_is_permanent 162→167).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    pub value: PermValue,
    pub negated: bool,
    pub skip: bool,
}

/// Permiso tal como lo devuelve `permissionlist` en vivo (fuente del catálogo).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePermission {
    /// Nombre tal como llegó (puede traer U+0332 en modo ts3: normalizar).
    pub name: String,
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
}

/// Propiedades de canal que gestiona el Bot Edicion (subconjunto editable).
///
/// `password` y `flag_default` son de un solo sentido: la contraseña no se
/// puede leer (el servidor solo dice si hay), y el flag de canal por defecto
/// no se puede poner ni quitar (regla G1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelProps {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Solo escritura.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Solo lectura: true si el canal tiene contraseña.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_set: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec_quality: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_clients: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_family_clients: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag_permanent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag_semi_permanent: Option<bool>,
    /// Solo lectura (G1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag_default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed_talk_power: Option<i64>,
}

/// Un canal del servidor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub cid: u32,
    pub parent: Option<u32>,
    /// Posición de orden entre hermanos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u64>,
    pub name: String,
    #[serde(default)]
    pub props: ChannelProps,
}

/// Un grupo de servidor o de canal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub kind: GroupKind,
    pub id: u32,
    pub name: String,
    /// type: 0 plantilla · 1 normal · 2 query (grupos de servidor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_: Option<u32>,
}

/// Referencia a un cliente (conectado o de la base de datos).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRef {
    pub cldbid: u32,
    /// Id de conexión si está conectado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clid: Option<u32>,
    pub nickname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uid: Option<String>,
    /// Grupos de servidor (sgid) explícitos.
    #[serde(default)]
    pub server_groups: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_group: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<u32>,
}
