//! Laboratorio de rendimiento del Bot Edicion (Fase 1 del plan de
//! rendimiento).
//!
//! EN: two real binaries share this crate:
//! * `seed` — populates the LOCAL TeaSpeak fixture with synthetic
//!   `[mcp-test] bench-*` data (channels, groups, throwaway clients) so the
//!   benchmarks measure a server with realistic weight.
//! * `bench` — JSON-RPC client over HTTP/1.1 that drives the MCP tools and
//!   records wall times into a CSV.
//!
//! ES: dos bins reales comparten este crate:
//! * `seed` — puebla el fixture TeaSpeak LOCAL con datos sintéticos
//!   `[mcp-test] bench-*` (canales, grupos, clientes desechables) para que
//!   los benchmarks midan un server con peso realista.
//! * `bench` — cliente JSON-RPC sobre HTTP/1.1 que ejercita las tools del
//!   MCP y registra walls en un CSV.
//!
//! # Regla de oro — producción prohibida / Golden rule — no production
//!
//! EN: both bins REFUSE to operate against hosts outside
//! [`guard::LOCAL_HOSTS`] (the local fixture and the compose network):
//! this is a lab, never a tool to poke a customer's server.
//!
//! ES: ambos bins se NIEGAN a operar contra hosts fuera de
//! [`guard::LOCAL_HOSTS`] (el fixture local y la red de compose): esto es
//! un laboratorio, jamás una herramienta para tocar el server de un
//! cliente.

pub mod guard;
