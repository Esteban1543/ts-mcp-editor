//! Fixtures reales (tarea 0.4, TeaSpeak 1.5.6) contra el códec (tarea 1.1).
//!
//! Formato de los `*.txt`: líneas `#` con metadatos de captura y líneas de
//! payload byte-fieles al cable (LF, UTF-8, sin `\r`, sin flags). Cada
//! comando tiene dos variantes: plano y `_ts3`; la variante `_ts3` inserta
//! U+0332 (combining low line) crudo en algunos permnames y el códec debe
//! conservarlo tal cual (es solo Unicode, no lleva escape).

use std::fs;
use std::path::{Path, PathBuf};

use bed_conn::codec::{
    CommandBuilder, ParsedCommand, PermLine, escape_value, parse_command, parse_permid,
    permission_categories, unescape_value,
};

/// Límites de categoría capturados en vivo (también en
/// `data/live/permissionlist_1.5.6_teaspeak.json`). OJO: el servidor repite
/// `group_id_end=21`, así que la secuencia es NO decreciente, no estricta.
const EXPECTED_BOUNDARIES: [u32; 26] = [
    0, 7, 13, 18, 21, 21, 33, 48, 81, 86, 88, 111, 132, 139, 156, 166, 172, 174, 198, 200, 261,
    274, 302, 316, 341, 359,
];

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
}

/// Líneas de payload de un fixture: sin cabeceras `#` ni líneas en blanco.
fn payload(name: &str) -> Vec<String> {
    let text = fs::read_to_string(fixtures_dir().join(name)).expect("fixture legible");
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Todos los fixtures `*.txt`, en orden determinista.
fn all_fixtures() -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(fixtures_dir())
        .expect("directorio de fixtures")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "txt"))
        .collect();
    files.sort();
    assert!(
        files.len() >= 42,
        "se esperaban ≥42 fixtures (21 pares), hay {}",
        files.len()
    );
    files
}

fn parse_fixture_line(file: &Path, line: &str) -> ParsedCommand {
    parse_command(line)
        .unwrap_or_else(|err| panic!("{}: fallo al parsear `{line}`: {err}", file.display()))
}

/// Todo payload de todo fixture (ambas variantes) parsea sin error.
#[test]
fn all_fixture_lines_parse() {
    let mut total = 0;
    for file in all_fixtures() {
        for line in payload(&file.file_name().unwrap().to_string_lossy()) {
            parse_fixture_line(&file, &line);
            total += 1;
        }
    }
    assert!(total >= 75, "payload inesperadamente corto: {total} líneas");
}

/// `error id=… msg=…` con los campos que consume la tarea 1.2.
#[test]
fn error_fixtures_keep_id_msg_and_extras() {
    for file in [
        "error_2568_insufficient_permissions.txt",
        "error_2568_insufficient_permissions_ts3.txt",
    ] {
        let cmd = parse_fixture_line(Path::new(file), &payload(file)[0]);
        assert_eq!(cmd.name, "error");
        assert_eq!(cmd.parts[0].get("id"), Some("2568"));
        assert_eq!(
            cmd.parts[0].get("msg"),
            Some("insufficient client permissions")
        );
        assert_eq!(cmd.parts[0].get("failed_permid"), Some("83"));
        assert_eq!(parse_permid("83"), Ok((83, false)));
    }

    for file in [
        "error_521_too_many_clones.txt",
        "error_521_too_many_clones_ts3.txt",
    ] {
        let cmd = parse_fixture_line(Path::new(file), &payload(file)[0]);
        assert_eq!(cmd.name, "error");
        assert_eq!(cmd.parts[0].get("id"), Some("521"));
        assert_eq!(
            cmd.parts[0].get("extra_msg"),
            Some("too many clones connected (ip)"),
            "extra_msg desescapado presente"
        );
    }

    for file in [
        "error_256_command_not_found_channellist.txt",
        "error_256_command_not_found_channellist_ts3.txt",
    ] {
        let cmd = parse_fixture_line(Path::new(file), &payload(file)[0]);
        assert_eq!(cmd.parts[0].get("id"), Some("256"));
        assert_eq!(cmd.parts[0].get("msg"), Some("command not found"));
    }

    // El fixture 3857 (corregido por el orquestador en tarea 1.0) registra el
    // error real del reúso de la key, sin return_code.
    for file in [
        "error_3857_token_use_limit.txt",
        "error_3857_token_use_limit_ts3.txt",
    ] {
        let cmd = parse_fixture_line(Path::new(file), &payload(file)[0]);
        assert_eq!(cmd.name, "error");
        assert_eq!(cmd.parts[0].get("id"), Some("3857"));
        assert_eq!(
            cmd.parts[0].get("msg"),
            Some("token has reached its use limit")
        );
        assert_eq!(cmd.parts[0].get("return_code"), None);
    }
}

/// Invariante de segmentación: cada permiso cae en la categoría cuyo rango
/// `(fin_anterior, id_end]` contiene su id; nada se pierde ni se duplica.
#[test]
fn permissionlist_chunks_segment_into_categories() {
    for file in ["permissionlist_chunk.txt", "permissionlist_chunk_ts3.txt"] {
        let lines = payload(file);
        assert_eq!(lines.len(), 1, "un solo comando notifypermissionlist");
        let cmd = parse_fixture_line(Path::new(file), &lines[0]);
        assert_eq!(cmd.name, "notifypermissionlist");

        let categories = permission_categories(&cmd.parts);
        let ends: Vec<u32> = categories.iter().map(|c| c.id_end).collect();
        assert_eq!(
            ends, EXPECTED_BOUNDARIES,
            "límites exactos (con el duplicado real de 21)"
        );
        for pair in ends.windows(2) {
            assert!(pair[0] <= pair[1], "límites no decrecientes: {pair:?}");
        }

        let total: usize = categories.iter().map(|c| c.perms.len()).sum();
        assert_eq!(total, 359, "las 359 entradas viven en alguna categoría");
        assert!(
            categories
                .iter()
                .all(|c| c.perms.iter().all(PermLine::is_identified))
        );

        // La categoría que abre (group_id_end=0) no contiene nada.
        assert!(categories[0].perms.is_empty());
        // El rango (21, 21] del marcador duplicado queda vacío.
        assert_eq!(categories[4].id_end, 21);
        assert_eq!(categories[5].id_end, 21);
        assert!(categories[5].perms.is_empty());

        // Invariante de rango contra el límite previo de cada categoría.
        let mut previous_end = 0;
        for category in &categories {
            for perm in &category.perms {
                let id = perm.id.expect("permissionlist siempre trae permid");
                assert!(
                    id > previous_end && id <= category.id_end,
                    "id {id} fuera de ({previous_end},{}]",
                    category.id_end
                );
            }
            previous_end = category.id_end;
        }

        // Spot check contra la captura: la categoría de fin 7 son los
        // b_serverinstance_* con ids 1..=7.
        let with_end_7 = &categories[1];
        assert_eq!(with_end_7.id_end, 7);
        assert_eq!(
            with_end_7.perms.iter().map(|p| p.id).collect::<Vec<_>>(),
            [
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7)
            ]
        );
        assert_eq!(
            with_end_7.perms[0].name.as_deref(),
            Some("b_serverinstance_help_view")
        );
        assert_eq!(
            with_end_7.perms[0].value_raw.as_deref(),
            None,
            "permissionlist no trae permvalue"
        );
    }
}

/// Los U+0332 de la variante `_ts3` sobreviven unescape sin cambios.
#[test]
fn ts3_variant_keeps_combining_low_line() {
    // Unit: escapar y desescapar no altera el carácter.
    let name = "b_client_\u{0332}music_create_temporary";
    assert_eq!(escape_value(name), name);
    assert_eq!(unescape_value(name).unwrap(), name);

    let cmd = parse_fixture_line(
        Path::new("permissionlist_chunk_ts3.txt"),
        &payload("permissionlist_chunk_ts3.txt")[0],
    );
    let marked: Vec<String> = cmd
        .parts
        .iter()
        .map(PermLine::from_part)
        .filter_map(|perm| perm.name)
        .filter(|name| name.contains('\u{0332}'))
        .collect();
    assert!(
        marked.len() >= 40,
        "captura _ts3 con nombres marcados: {}",
        marked.len()
    );
    for expected in [
        "b_virtualserver_modify_default_\u{0332}musicgroup",
        "b_client_\u{0332}music_create_temporary",
        "b_\u{0332}playlist_create",
        "b_client_ban_\u{0332}hwid",
    ] {
        assert!(
            marked.iter().any(|name| name == expected),
            "falta {expected} en los nombres marcados"
        );
    }

    let lines = payload("servergrouppermlist_ts3.txt");
    let cmd = parse_fixture_line(Path::new("servergrouppermlist_ts3.txt"), &lines[0]);
    let names: Vec<&str> = cmd
        .parts
        .iter()
        .filter_map(|part| part.get("permsid"))
        .collect();
    assert!(names.contains(&"b_client_\u{0332}music_create_temporary"));
    assert!(names.contains(&"b_\u{0332}playlist_create"));
}

/// Todos los fixtures `*permlist*`: cada parte rinde una PermLine
/// identificable y con value/negated/skip sanos.
#[test]
fn permlist_fixtures_yield_identified_perm_lines() {
    let files: Vec<String> = all_fixtures()
        .into_iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .filter(|name| name.contains("permlist"))
        .collect();
    // channelpermlist, channelgrouppermlist, channelclientpermlist,
    // clientpermlist y servergrouppermlist, cada uno con su variante _ts3.
    assert_eq!(files.len(), 10, "fixtures *permlist* esperados: {files:?}");

    for file in files {
        let lines = payload(&file);
        let cmd = parse_fixture_line(Path::new(&file), &lines[0]);
        let name = cmd.name.clone();
        assert!(name.starts_with("notify"), "{file}: {name}");
        assert!(!cmd.parts.is_empty());
        for part in &cmd.parts {
            let perm = PermLine::from_part(part);
            assert!(perm.is_identified(), "{file}: parte sin permid ni permsid");
            assert_eq!(
                perm.value,
                perm.value_raw
                    .as_deref()
                    .and_then(|raw| raw.parse::<i64>().ok()),
                "{file}: value coherente con el raw"
            );
            assert_eq!(perm.negated, Some(false), "{file}");
            assert_eq!(perm.skip, Some(false), "{file}");
        }
    }
}

/// `permoverview` trae pares grant/apply con el bit 0x8000 (`p=22` vs `p=32790`).
#[test]
fn permoverview_distinguishes_grant_and_apply() {
    for file in ["permoverview.txt", "permoverview_ts3.txt"] {
        let lines = payload(file);
        let cmd = parse_fixture_line(Path::new(file), &lines[0]);
        assert_eq!(cmd.name, "notifypermoverview");
        assert_eq!(cmd.parts[0].get("cldbid"), Some("4"));

        let mut grants = 0;
        let mut applies = 0;
        for part in &cmd.parts {
            if let Some(raw) = part.get("p") {
                let wire: u32 = raw.parse().expect("p numérico");
                let (id, is_grant) = parse_permid(raw).expect("p numérico");
                assert_eq!(id, wire & !0x8000, "parse_permid quita el bit de grant");
                assert_eq!(is_grant, wire & 0x8000 != 0);
                if is_grant {
                    grants += 1;
                } else {
                    applies += 1;
                }
                // Claves cortas de permoverview: no mapean a PermLine.
                let perm = PermLine::from_part(part);
                assert_eq!(perm.id, None, "p= no es permid=");
            }
        }
        assert!(
            grants > 0 && applies > 0,
            "captura con ambos halves: {grants} grant / {applies} apply"
        );
        assert_eq!(parse_permid("32790"), Ok((22, true)));
    }
}

/// Campos vacíos reales (claves sin `=`) y Unicode crudo en channellist.
#[test]
fn channellist_keeps_bare_keys_and_unicode() {
    for file in ["channellist.txt", "channellist_ts3.txt"] {
        let lines = payload(file);
        assert_eq!(lines.len(), 3);
        let first = parse_fixture_line(Path::new(file), &lines[0]);
        assert_eq!(first.name, "channellist");
        assert_eq!(
            first.parts[0].get("channel_topic"),
            Some(""),
            "clave sin `=` = valor vacío"
        );
        assert_eq!(first.parts[0].get("channel_name_phonetic"), Some(""));

        let spacer = parse_fixture_line(Path::new(file), &lines[1]);
        assert_eq!(
            spacer.parts[0].get("channel_name"),
            Some("[cspacer01]┏╋━━━━━━◥◣◆◢◤━━━━━━╋┓"),
            "Unicode crudo del cable intacto"
        );

        let finished = parse_fixture_line(Path::new(file), &lines[2]);
        assert_eq!(finished.name, "channellistfinished");
        assert!(finished.parts[0].fields.is_empty() && finished.parts[0].flags.is_empty());
    }
}

/// Muestreo de respuestas reales: desescape y campos clave.
#[test]
fn response_fixtures_keep_meaningful_values() {
    let cmd = parse_fixture_line(
        Path::new("notifyservergroupsbyclientid.txt"),
        &payload("notifyservergroupsbyclientid.txt")[0],
    );
    assert_eq!(cmd.name, "notifyservergroupsbyclientid");
    assert_eq!(cmd.parts.len(), 2);
    assert_eq!(cmd.parts[0].get("name"), Some("Server Admin"));
    assert_eq!(cmd.parts[1].get("sgid"), Some("43"));

    let cmd = parse_fixture_line(Path::new("tokenlist.txt"), &payload("tokenlist.txt")[0]);
    assert_eq!(cmd.parts.len(), 2);
    assert_eq!(
        cmd.parts[0].get("token_description"),
        Some("[mcp-test] cap-token")
    );

    for file in ["version_response.txt", "version_response_ts3.txt"] {
        let cmd = parse_fixture_line(Path::new(file), &payload(file)[0]);
        // Respuesta de solo campos (`version=…`): sin nombre de comando,
        // igual que el parser de referencia tsproto.
        assert_eq!(cmd.name, "");
        assert_eq!(cmd.parts[0].get("version"), Some("1.5.6"));
        assert_eq!(cmd.parts[0].get("build"), Some("1622030009"));
        assert_eq!(cmd.parts[0].get("platform"), Some("Linux"));
    }

    // El fixture "notifycliententerview" real trae un notifyclientmoved con
    // `reasonmsg` como clave a secas (valor vacío).
    let cmd = parse_fixture_line(
        Path::new("notifycliententerview.txt"),
        &payload("notifycliententerview.txt")[0],
    );
    assert_eq!(cmd.name, "notifyclientmoved");
    assert_eq!(cmd.parts[0].get("reasonmsg"), Some(""));
}

/// Eco: reconstruir con `CommandBuilder` las líneas de fixtures seleccionados
/// (sin claves a secas) produce exactamente los bytes del cable.
#[test]
fn builder_rebuilds_fixture_lines_byte_faithful() {
    let rebuild = |cmd: &ParsedCommand| -> String {
        // Cada parte del comando se pasa como una entrada del lote: sin
        // argumentos comunes, la primera entrada se fusiona con la parte
        // activa (vacía) y el resto abre partes nuevas con `|`.
        let entries: Vec<CommandBuilder> = cmd
            .parts
            .iter()
            .map(|part| {
                let mut entry = CommandBuilder::new("");
                for (key, value) in &part.fields {
                    entry = entry.arg(key, value);
                }
                for flag in &part.flags {
                    entry = entry.flag(flag);
                }
                entry
            })
            .collect();
        CommandBuilder::new(cmd.name.clone())
            .batch(entries)
            .to_line()
    };

    let candidates = [
        "version_response.txt",
        "tokenlist.txt",
        "servergrouplist.txt",
        "channelgrouplist.txt",
        "notifyservergroupsbyclientid.txt",
        "notifyservergroupsbyclientid_ts3.txt",
        "permfind.txt",
        "permoverview.txt",
        "servergrouppermlist.txt",
        "servergrouppermlist_ts3.txt",
        "permissionlist_chunk.txt",
        "permissionlist_chunk_ts3.txt",
        "error_2568_insufficient_permissions.txt",
        "error_521_too_many_clones.txt",
    ];
    for file in candidates {
        for line in payload(file) {
            let cmd = parse_fixture_line(Path::new(file), &line);
            assert_eq!(rebuild(&cmd), line, "eco byte-fiel de {file}");
        }
    }
}
