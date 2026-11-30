//! Capa de conexión del Bot Edicion: cliente del protocolo TS3/TeaSpeak por UDP
//! sobre el fork de `tsclientlib` vendido en `vendor/` (decisión D3 del plan).
//!
//! Módulos (FASE 1): códec (`codec`), errores tipados (`error`), actor de
//! conexión (`connection` + `ratelimit`), identidades y secretos (`identity`,
//! `secrets`). Cada módulo se rellena en su tarea correspondiente.

pub mod codec;
pub mod connection;
pub mod error;
pub mod identity;
pub mod ratelimit;
pub mod secrets;

// Reexport de la instantánea de contadores de rendimiento (Fase 0 del plan
// de rendimiento): la capa bot-edicion la lee alrededor de cada tool.
pub use connection::ConnStats;
