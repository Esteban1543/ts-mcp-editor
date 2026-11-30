//! Guard antiproducción del laboratorio (Fase 1 del plan de rendimiento).
//!
//! EN: the perf-lab bins must NEVER run against a production TeaSpeak or a
//! production MCP endpoint. Every host parsed from `--host` (seed) or
//! `--url` (bench) is checked against [`LOCAL_HOSTS`] — the local fixture
//! plus the compose service names — and anything else aborts with a clear
//! message BEFORE any connection is opened.
//!
//! ES: los bins de perf-lab NUNCA deben correr contra un TeaSpeak o un
//! endpoint MCP de producción. Todo host parseado de `--host` (seed) o
//! `--url` (bench) se comprueba contra [`LOCAL_HOSTS`] — el fixture local
//! más los nombres de servicio de compose — y cualquier otra cosa aborta
//! con un mensaje claro ANTES de abrir conexión.
//!
//! EN: the failure is a plain `Err(String)` (no panic): the bins print it
//! and exit non-zero, and unit tests assert the verdicts directly.
//! ES: el fallo es un `Err(String)` plano (sin pánico): los bins lo
//! imprimen y salen con código no cero, y los tests de unidad asertan los
//! veredictos directamente.

/// Hosts permitidos: el fixture local, el loopback en todas sus grafías y
/// los nombres de servicio de la red de compose (`teaspeak`, `bot-edicion`,
/// `mcp` — el nombre del servicio MCP del plan de rendimiento).
///
/// EN: allowed hosts: the local fixture, loopback in all its spellings, and
/// the compose network service names.
pub const LOCAL_HOSTS: &[&str] = &[
    "teaspeak",
    "127.0.0.1",
    "localhost",
    "::1",
    "172.17.0.1",
    "bot-edicion",
    "mcp",
];

/// ¿El host está en la lista local? Comparación exacta (los nombres de
/// compose y las IPs no llevan mayúsculas ni espacios).
///
/// EN: is the host in the local list? Exact comparison.
#[must_use]
pub fn host_allowed(host: &str) -> bool {
    LOCAL_HOSTS.contains(&host)
}

/// Verifica el host o devuelve el mensaje de aborto (regla de oro del
/// laboratorio). `bin` sólo alimenta el mensaje.
///
/// EN: validates the host or returns the abort message (lab golden rule);
/// `bin` only feeds the message.
///
/// # Errors
///
/// `Err` con el mensaje bilingüe de PRODUCCIÓN PROHIBIDA si el host no está
/// en [`LOCAL_HOSTS`].
pub fn ensure_local_host(host: &str, bin: &str) -> Result<(), String> {
    if host_allowed(host) {
        return Ok(());
    }
    Err(format!(
        "PRODUCCIÓN PROHIBIDA / production forbidden: {bin} rechaza el host '{host}' \
         porque no está en la lista local {LOCAL_HOSTS:?} (fixture de laboratorio y \
         red de compose). Vuelve a apuntar al fixture local (p. ej. --host teaspeak / \
         --url http://127.0.0.1:8766/mcp) y reintenta."
    ))
}

/// Extrae el host de una URL `http://<host>[:<port>]/<path>` (sin cliente
/// HTTP: el bench parsea a mano, igual que e2e_http). Grafías sin esquema
/// se aceptan (`<host>:<port>/...`).
///
/// EN: extracts the host from an `http://<host>[:<port>]/<path>` URL (no
/// HTTP client: bench parses by hand, like e2e_http).
#[must_use]
pub fn host_from_url(url: &str) -> String {
    let rest = url.strip_prefix("http://").unwrap_or(url);
    let rest = rest.strip_prefix("https://").unwrap_or(rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    // IPv6 literal `[::1]:8766` → el corchete cierra la autoridad.
    if let Some(sin_corchete) = authority.strip_prefix('[')
        && let Some((host, _)) = sin_corchete.split_once(']')
    {
        return host.to_owned();
    }
    match authority.rsplit_once(':') {
        // Puerto tras el último ':' (IPv6 puro "::1" sin corchetes no lleva
        // puerto: se devuelve entero).
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => h.to_owned(),
        _ => authority.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_acepta_lo_local() {
        for host in LOCAL_HOSTS {
            assert!(host_allowed(host), "{host} debe estar permitido");
            assert!(ensure_local_host(host, "seed").is_ok());
        }
    }

    #[test]
    fn allowlist_rechaza_produccion() {
        for host in [
            "203.0.113.10",
            "ts.miempresa.com",
            "8.8.8.8",
            "teaspeak.evil.io",
        ] {
            assert!(!host_allowed(host), "{host} debe rechazarse");
            let err = ensure_local_host(host, "bench").unwrap_err();
            assert!(
                err.contains("PRODUCCIÓN PROHIBIDA") && err.contains(host) && err.contains("bench"),
                "mensaje claro con el bin y el host: {err}"
            );
        }
    }

    #[test]
    fn host_de_url_se_parsea() {
        assert_eq!(host_from_url("http://127.0.0.1:8766/mcp"), "127.0.0.1");
        assert_eq!(host_from_url("http://mcp:8766/mcp"), "mcp");
        assert_eq!(host_from_url("http://teaspeak:9987"), "teaspeak");
        assert_eq!(host_from_url("http://localhost:8766"), "localhost");
        assert_eq!(host_from_url("http://[::1]:8766/mcp"), "::1");
        // Sin esquema ni puerto (grafía laxa): todo es el host.
        assert_eq!(host_from_url("bot-edicion/mcp"), "bot-edicion");
        assert_eq!(host_from_url("172.17.0.1:8766/mcp"), "172.17.0.1");
        // Host de producción identico a un prefijo permitido NO cola.
        assert_ne!(host_from_url("http://mcp.evil.io:1/x"), "mcp");
    }

    /// Vectores de BYPASS del guard (review Fase 1b): el parser debe seguir
    /// siendo FAIL-CLOSED — cualquier grafía que no sea el literal de la
    /// lista acaba RECHAZADA por `ensure_local_host`. Se clavan con tests
    /// para que una refactorización del parser no abra el hueco en silencio.
    #[test]
    fn vectores_de_bypass_siguen_fallo_cerrado() {
        // userinfo: la autoridad completa "usuario@mcp" NO es "mcp".
        assert_ne!(host_from_url("http://usuario@mcp:8766/mcp"), "mcp");
        assert!(!host_allowed(&host_from_url("http://usuario@mcp:8766/mcp")));
        // Esquema en mayúsculas: el strip no casa → "HTTP:" no está en lista.
        let mayus = host_from_url("HTTP://mcp:8766/mcp");
        assert!(!host_allowed(&mayus), "grafía mayúscula rechazada: {mayus}");
        // Trailing dot / grafías vecinas.
        assert!(!host_allowed("127.0.0.1."));
        assert!(!host_allowed("mcp."));
        assert!(!host_allowed("0.0.0.0"));
        assert!(!host_allowed("::ffff:127.0.0.1"));
    }
}
