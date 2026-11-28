//! Redacción de líneas crudas (IPs, valores de token, UIDs) y escape TS3.
//!
//! La cinta de `Session` guarda el cable SIN redactar (solo en memoria);
//! todo lo que se persiste (docs, JSON, fixtures, logs de veredicto)
//! pasa por [`redact_line`]. El redactor del fork (parche 0006) solo
//! cubre el log de tracing; aquí cubrimos el resto.

/// Escapa un valor como el protocolo TS3 (mismo mapa que el fork).
pub(crate) fn escape_ts3(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\u{0b}' => out.push_str("\\v"),
            '\u{0c}' => out.push_str("\\f"),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '|' => out.push_str("\\p"),
            ' ' => out.push_str("\\s"),
            '/' => out.push_str("\\/"),
            c => out.push(c),
        }
    }
    out
}

/// Argumentos cuyo valor es un identificador único de cliente (UID):
/// público en el protocolo, pero los artifacts van anonimizados.
const UID_ARGS: [&str; 6] = [
    "client_unique_identifier",
    "invokeruid",
    "cluid",
    "uid",
    "client_lastip",
    "connection_client_ip",
];

/// Argumentos cuyo valor es una privilege key.
const TOKEN_ARGS: [&str; 2] = ["token", "token_key"];

/// Argumentos que pueden llevar una IP (valor tipo dirección).
const IP_ARGS: [&str; 3] = ["ip", "virtualserver_ip", "client_lastip"];

/// Redacta una línea cruda del cable: `token=…` → `token=REDACTED`
/// (privilege keys, D7), UIDs de cliente → `REDACTED`, IPs → `REDACTED`.
/// Mantiene la estructura byte-fiel (escapes, orden, campos vacíos).
pub(crate) fn redact_line(line: &str) -> String {
    // Trabajo por trozos: separadores seguros del protocolo TS3 son ' ',
    // '|' y '='. Los valores escapados jamás contienen ' ' ni '|' literales.
    let mut out = String::with_capacity(line.len());
    for chunk in split_keep_separators(line) {
        match chunk.find('=') {
            Some(eq) if eq > 0 => {
                let (arg, rest) = chunk.split_at(eq);
                let (value, sep) = match rest[1..].find([' ', '|']) {
                    Some(i) => (&rest[1..1 + i], &rest[1 + i..]),
                    None => (&rest[1..], ""),
                };
                let replacement = replacement_for(arg, value);
                out.push_str(arg);
                out.push('=');
                out.push_str(replacement.unwrap_or(value));
                out.push_str(sep);
            }
            _ => out.push_str(chunk),
        }
    }
    out
}

/// Divide la línea conservando los separadores (' ' y '|') al final de cada
/// trozo, como el redactor del fork (parche 0006).
fn split_keep_separators(line: &str) -> impl Iterator<Item = &str> {
    let mut rest = line;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        match rest.find([' ', '|']) {
            Some(i) => {
                let (chunk, next) = rest.split_at(i + 1);
                rest = next;
                Some(chunk)
            }
            None => {
                let chunk = rest;
                rest = "";
                Some(chunk)
            }
        }
    })
}

/// ¿Debe redactarse el valor de este argumento?
fn replacement_for(arg: &str, value: &str) -> Option<&'static str> {
    if TOKEN_ARGS.contains(&arg) && !value.is_empty() {
        return Some("REDACTED");
    }
    if UID_ARGS.contains(&arg) && !value.is_empty() {
        return Some("REDACTED");
    }
    if IP_ARGS.contains(&arg) && !value.is_empty() && looks_like_ip(value) {
        return Some("REDACTED");
    }
    None
}

/// Heurística de valor-IP: IPv4/IPv6 textual (con corchetes del protocolo).
fn looks_like_ip(value: &str) -> bool {
    let v = value.trim_start_matches('[').trim_end_matches(']');
    if v.contains(':') {
        // IPv6: solo dígitos, ':', '.' y hex.
        return v
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    }
    if v.matches('.').count() == 3
        && v.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    false
}

/// Normaliza un permsid del cable para COMPARAR: TeaSpeak 1.5.6 mapea los
/// nombres de permiso por tipo de cliente (resources/permission_mapping.txt)
/// y en modo TS3 devuelve 43 nombres con un carácter COMBINING LOW LINE
/// (U+0332) insertado, p. ej. `b_client_̲music_create_temporary` /
/// `i_client_max_clones_̲hwid` (la ESCRITURA con el nombre limpio
/// funciona: la comparación cruda daría falsos «ausente»).
pub(crate) fn normalize_permsid(name: &str) -> String {
    name.chars().filter(|c| *c != '\u{0332}').collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_ts3_cubre_el_mapa() {
        assert_eq!(escape_ts3("a b"), "a\\sb");
        assert_eq!(escape_ts3("a|b"), "a\\pb");
        assert_eq!(escape_ts3("a/b"), "a\\/b");
        assert_eq!(escape_ts3("a\\b"), "a\\\\b");
        assert_eq!(escape_ts3("a\nb"), "a\\nb");
        assert_eq!(escape_ts3("niño"), "niño");
    }

    #[test]
    fn redacta_tokens() {
        assert_eq!(
            redact_line("notifytokenadd token=abcDEF123 token_type=0"),
            "notifytokenadd token=REDACTED token_type=0"
        );
        assert_eq!(
            redact_line("privilegekeyuse token=xyz return_code=3"),
            "privilegekeyuse token=REDACTED return_code=3"
        );
        // token_id1 (número, otro argumento) NO se toca.
        assert_eq!(
            redact_line("tokenadd tokenid1=21 tokenid2=0"),
            "tokenadd tokenid1=21 tokenid2=0"
        );
    }

    #[test]
    fn redacta_uids() {
        assert_eq!(
            redact_line(
                "notifycliententerview clid=2 client_unique_identifier=tDfzrFwtOs+Z= client_nickname=x"
            ),
            "notifycliententerview clid=2 client_unique_identifier=REDACTED client_nickname=x"
        );
        assert_eq!(
            redact_line("notifypermoverview invokeruid=uA0U7t4= p=1"),
            "notifypermoverview invokeruid=REDACTED p=1"
        );
    }

    #[test]
    fn redacta_ips() {
        assert_eq!(
            redact_line("notifyclientinfo connection_client_ip=172.18.0.3 clid=2"),
            "notifyclientinfo connection_client_ip=REDACTED clid=2"
        );
        assert_eq!(redact_line("cid=1 ip=[::1] x=2"), "cid=1 ip=REDACTED x=2");
        // ip= vacío se mantiene (estructura byte-fiel).
        assert_eq!(redact_line("ip= name=x"), "ip= name=x");
    }

    #[test]
    fn redacta_multiparte() {
        assert_eq!(
            redact_line("a=1 token=K|b=2 token=K2 c=3"),
            "a=1 token=REDACTED|b=2 token=REDACTED c=3"
        );
    }

    #[test]
    fn no_toca_otros_campos() {
        let line = "notifyservergrouplist sgid=1 type=2 name=Guest\\sServer\\sQuery sortid=0";
        assert_eq!(redact_line(line), line);
    }

    #[test]
    fn normaliza_permsids_con_combinante() {
        // Quirk TeaSpeak 1.5.6 (modo TS3): permission_mapping.txt inserta
        // U+0332 en 43 nombres.
        assert_eq!(
            normalize_permsid("b_client_̲music_create_temporary"),
            "b_client_music_create_temporary"
        );
        assert_eq!(
            normalize_permsid("i_client_max_clones_̲hwid"),
            "i_client_max_clones_hwid"
        );
        assert_eq!(
            normalize_permsid("b_channel_create_temporary"),
            "b_channel_create_temporary"
        );
    }
}
