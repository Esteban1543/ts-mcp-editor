//! Tests OFFLINE de compatibilidad del fork vendido de `tsclientlib` (tarea 1.0).
//!
//! Sin servidor y sin red: prueban las conductas del fork que bed-conn usa y que
//! se pueden verificar con las APIs públicas de `tsclientlib` /
//! `tsproto-packets` (ver `vendor/PATCHES.md` para el detalle y la evidencia de
//! cada parche). Lo que exige un servidor real (handshake pre-3.1, login
//! TeaSpeak, redacción de logs, emisión de `StreamItem::RawCommand`) NO se
//! simula aquí: está probado en vivo en Fase 0 (`spikes/phase0/`, ver la
//! sección "Prueba offline" de cada parche en `vendor/PATCHES.md`).

use std::fs;
use std::path::Path;

use tsclientlib::messages::ParseError;
use tsclientlib::{InMessage, TsError};
use tsproto_packets::S2C_HEADER_LEN;
use tsproto_packets::commands::{CommandItem, CommandParser};
use tsproto_packets::packets::{Direction, Flags, InHeader, OutC2SInit4, OutCommand, PacketType};

/// Empaqueta `content` como la carga de un paquete de comando S2C con cabecera
/// válida (11 bytes: MAC a cero — no se valida al parsear comandos —, packet id
/// y tipo `Command`).
fn s2c_packet(content: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(S2C_HEADER_LEN + content.len());
    data.extend_from_slice(&[0; 8]);
    data.extend_from_slice(&1u16.to_be_bytes());
    data.push(PacketType::Command as u8);
    data.extend_from_slice(content);
    data
}

/// Parsea un paquete crudo S2C por la misma ruta que usa tsclientlib al
/// recibirlo: `InMessage::new(header, content)`.
fn parse_s2c(packet: &[u8]) -> Result<InMessage, ParseError> {
    let header = InHeader::new(Direction::S2C, packet);
    InMessage::new(&header, &packet[S2C_HEADER_LEN..])
}

/// Línea de comando de un fixture (sin comentarios `#` ni líneas vacías).
fn fixture_line(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let text = fs::read_to_string(&path).expect("fixture debe existir");
    for line in text.lines() {
        let line = line.trim();
        if !line.is_empty() && !line.starts_with('#') {
            return line.to_string();
        }
    }
    panic!("fixture {name} no trae ninguna línea de comando");
}

/// Parse → serializa de nuevo un comando crudo (mismo roundtrip que usa
/// upstream en su propio test de `commands.rs`).
fn rebuild(name: &[u8], items: CommandParser<'_>) -> String {
    let mut cmd = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        std::str::from_utf8(name).unwrap(),
    );
    for item in items {
        match item {
            CommandItem::NextCommand => cmd.start_new_part(),
            CommandItem::Argument(arg) => {
                cmd.write_arg(
                    std::str::from_utf8(arg.name()).unwrap(),
                    &arg.value().get_str().unwrap(),
                );
            }
        }
    }
    String::from_utf8(cmd.into_packet().content().to_vec()).unwrap()
}

/// Serie de comandos de una parte del `error` parseado (los rechazos llegan
/// como una parte por cada parte del comando enviado).
fn error_parts(msg: InMessage) -> Vec<(TsError, String, Option<String>, Option<String>)> {
    match msg {
        InMessage::CommandError(err) => err
            .iter()
            .map(|p| {
                (
                    p.id,
                    p.message.clone(),
                    p.return_code.clone(),
                    p.extra_message.clone(),
                )
            })
            .collect(),
        other => panic!("se esperaba InMessage::CommandError, llegó {other:?}"),
    }
}

#[test]
fn out_command_serializes_escaped_args_and_return_code() {
    // Args con caracteres TS3 (espacio, |, \, \n) y el return_code que bed-conn
    // adjunta a cada comando (D8: un return_code pendiente por comando).
    let mut cmd = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        "sendtextmessage",
    );
    cmd.write_arg("targetmode", &1u8);
    let msg = "hola mundo";
    cmd.write_arg("msg", &msg);
    let msg2 = "a|b\\c";
    cmd.write_arg("msg2", &msg2);
    cmd.write_bin_arg("note", b"\n");
    cmd.write_arg("return_code", &17u32);

    let packet = cmd.into_packet();
    let content = String::from_utf8(packet.content().to_vec()).unwrap();
    // Escape exacto del cable: espacio → \s, | → \p, \ → \\, \n → \n.
    assert_eq!(
        content,
        "sendtextmessage targetmode=1 msg=hola\\smundo msg2=a\\pb\\\\c note=\\n return_code=17"
    );

    // Roundtrip: lo que el servidor recibe se puede volver a parsear con los
    // valores originales (unescaping).
    let (name, parser) = CommandParser::new(packet.content());
    assert_eq!(name, b"sendtextmessage");
    let mut args = Vec::new();
    for item in parser {
        if let CommandItem::Argument(arg) = item {
            args.push((
                String::from_utf8(arg.name().to_vec()).unwrap(),
                arg.value().get_str().unwrap().into_owned(),
            ));
        }
    }
    assert_eq!(args[0], ("targetmode".into(), "1".into()));
    assert_eq!(args[1], ("msg".into(), "hola mundo".into()));
    assert_eq!(args[2], ("msg2".into(), "a|b\\c".into()));
    assert_eq!(args[3], ("note".into(), "\n".into()));
    assert_eq!(args[4], ("return_code".into(), "17".into()));
}

#[test]
fn out_command_flag_without_value_like_teaspeak() {
    // El patrón exacto del flag `-teaspeak` del parche 0003 (parche 0003):
    // argumento SIN `=` y sin valor, y no debe dejar `=` colgando.
    let mut cmd = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        "clientinitiv",
    );
    let alpha = "AA==";
    cmd.write_arg("alpha", &alpha);
    cmd.write_bin_arg("-teaspeak", b"");

    let packet = cmd.into_packet();
    assert_eq!(
        String::from_utf8(packet.content().to_vec()).unwrap(),
        "clientinitiv alpha=AA== -teaspeak"
    );

    // Al parsearlo el flag existe con valor vacío (no es un arg normal `x=`).
    let (name, parser) = CommandParser::new(packet.content());
    assert_eq!(name, b"clientinitiv");
    let mut saw_flag = false;
    for item in parser {
        if let CommandItem::Argument(arg) = item
            && arg.name() == b"-teaspeak"
        {
            saw_flag = true;
            assert_eq!(arg.value().get_raw(), b"");
            assert_eq!(arg.value().get_str().unwrap().into_owned(), "");
        }
    }
    assert!(saw_flag, "el flag -teaspeak debe conservarse al parsear");
}

#[test]
fn out_c2s_init4_appends_teaspeak_flag() {
    // Parche 0003: OutC2SInit4::new gana `teaspeak: bool` y añade el flag al
    // FINAL del clientinitiv, tras `ot=1 ip`. Formato byte-exacto del cable.
    // El paquete Init lleva datos binarios (mac, version, claves…) delante del
    // comando; recortamos desde el marcador `clientinitiv `.
    let x = [7u8; 64];
    let n = [9u8; 64];
    let random2 = [3u8; 100];
    let y = [5u8; 64];
    let alpha = [1u8; 10];
    let omega = [2u8; 64];

    let with_flag = OutC2SInit4::new(
        1508985573, &x, &n, 24, &random2, &y, &alpha, &omega, "", true,
    );
    let without_flag = OutC2SInit4::new(
        1508985573, &x, &n, 24, &random2, &y, &alpha, &omega, "", false,
    );

    let init_cmd = |packet: &tsproto_packets::packets::OutPacket| -> String {
        let data = packet.content();
        let start = data
            .windows(b"clientinitiv ".len())
            .position(|w| w == b"clientinitiv ")
            .expect("el paquete Init4 debe traer el comando clientinitiv");
        String::from_utf8(data[start..].to_vec()).unwrap()
    };

    let with = init_cmd(&with_flag);
    let without = init_cmd(&without_flag);

    assert!(with.starts_with("clientinitiv alpha="), "llegó: {with}");
    assert!(with.contains(" ot=1 ip"), "llegó: {with}");
    assert!(
        with.ends_with(" -teaspeak"),
        "el flag debe ser el último argumento: {with}"
    );
    assert!(
        !without.contains("-teaspeak"),
        "sin el flag no debe aparecer: {without}"
    );
    assert!(without.ends_with("ip"), "llegó: {without}");
    // El flag es la ÚNICA diferencia entre ambos paquetes.
    assert_eq!(with.strip_suffix(" -teaspeak").unwrap(), without);
}

#[test]
fn out_command_multipart_batching_roundtrip() {
    // Batching multiparte con `|` (una sola trama con N comandos; bed-conn lo
    // usa para amortizar el rate limiter, p. ej. permisos en lote en 0.4).
    let mut cmd = OutCommand::new(
        Direction::C2S,
        Flags::empty(),
        PacketType::Command,
        "channelcreate",
    );
    let primero = "[mcp-test] uno";
    cmd.write_arg("channel_name", &primero);
    cmd.start_new_part();
    let segundo = "[mcp-test] dos";
    cmd.write_arg("channel_name", &segundo);

    let packet = cmd.into_packet();
    let content = String::from_utf8(packet.content().to_vec()).unwrap();
    assert_eq!(
        content,
        "channelcreate channel_name=[mcp-test]\\suno|channel_name=[mcp-test]\\sdos"
    );

    // El parseo separa exactamente 2 partes con sus valores.
    let (_, parser) = CommandParser::new(packet.content());
    let mut parts: Vec<Vec<(String, String)>> = vec![Vec::new()];
    for item in parser {
        match item {
            CommandItem::NextCommand => parts.push(Vec::new()),
            CommandItem::Argument(arg) => parts.last_mut().unwrap().push((
                String::from_utf8(arg.name().to_vec()).unwrap(),
                arg.value().get_str().unwrap().into_owned(),
            )),
        }
    }
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts[0],
        vec![("channel_name".into(), "[mcp-test] uno".into())]
    );
    assert_eq!(
        parts[1],
        vec![("channel_name".into(), "[mcp-test] dos".into())]
    );
}

#[test]
fn error_3857_token_use_limit_parses_after_patch_0007() {
    // Parche 0007: `token_use_limit_reached` = 0x0f11 (3857) en Errors.csv.
    // Línea byte-fiel del cable (task 0.3, .data/phase0/enrollment.json), con
    // el return_code que el servidor ecoa. OJO: la fixture
    // error_3857_token_use_limit.txt quedó capturada por error con `error
    // id=0` (bug de captura del spike 0.4, reportado); la línea aquí es la
    // documentada en el parche y en el spike.
    let line = "error id=3857 msg=token\\shas\\sreached\\sits\\suse\\slimit return_code=12";
    let msg = parse_s2c(&s2c_packet(line.as_bytes())).expect("3857 debe estar en la tabla");

    let parts = error_parts(msg);
    assert_eq!(parts.len(), 1, "una sola parte para una respuesta simple");
    let (id, message, return_code, extra) = &parts[0];
    assert_eq!(
        id,
        &TsError::TokenUseLimitReached,
        "el id 3857 debe resolver a la fila del parche 0007"
    );
    assert_eq!(message, "token has reached its use limit");
    assert_eq!(
        return_code,
        &Some("12".to_string()),
        "el return_code pendiente se empareja con esta parte"
    );
    assert!(extra.is_none());
}

#[test]
fn unknown_error_id_breaks_parse_documenting_gap() {
    // Documenta el hueco que motiva el parche 0007: un id FUERA de la tabla
    // (0x0f01 = 3841, hueco TS3 entre 0x0f00 y 0x1000) rompe el parseo tipado
    // del comando `error` completo; tsclientlib lo descarta y el return_code
    // pendiente moriría en timeout silencioso. Fallback real: la línea cruda
    // del parche 0008. (Si TeaSpeak devuelve un id nuevo, añadir la fila al
    // CSV con evidencia, ver PATCHES.md.)
    let line = "error id=3841 msg=unknown\\steaspeak\\scode return_code=5";
    match parse_s2c(&s2c_packet(line.as_bytes())) {
        Err(ParseError::InvalidValue { arg, value }) => {
            assert_eq!(arg, "Id");
            assert_eq!(value, "3841");
        }
        other => panic!("un id desconocido debe romper el parseo tipado, llegó {other:?}"),
    }
}

#[test]
fn error_521_keeps_extra_msg_after_patch_0009() {
    // Parche 0009: el parseo tipado conserva `extra_msg` (parches 0008/0009 lo
    // acarrean hasta Error::ConnectTs en vivo; esta parte es offline).
    let line = fixture_line("error_521_too_many_clones.txt");
    let msg = parse_s2c(&s2c_packet(line.as_bytes())).expect("la fixture 521 debe parsear");

    let parts = error_parts(msg);
    assert_eq!(parts.len(), 1);
    let (id, message, return_code, extra) = &parts[0];
    assert_eq!(id, &TsError::ClientTooManyClonesConnected);
    assert_eq!(message, "too many clones already connected");
    assert_eq!(
        extra.as_deref(),
        Some("too many clones connected (ip)"),
        "el sufijo (ip) distingue el cheque de clones por IP del de hwid/uid (caps 0.4/K)"
    );
    assert_eq!(
        return_code, &None,
        "un rechazo de handshake no lleva return_code"
    );
}

#[test]
fn error_530_client_join_rate_limit_parses_after_patch_0010() {
    // Parche 0010: `client_join_rate_limit_reached` = 0x0212 (530) en Errors.csv.
    // Línea byte-fiel del cable (task 1.3, fixture local TeaSpeak 1.5.6): tras
    // varias conexiones rápidas sucesivas desde una IP, el servidor rechaza el
    // handshake con este id. Sin la fila, la línea no parsea tipada y el
    // rechazo llegaba enmascarado como `InitserverTimeout` (5 s). Igual que el
    // 521 (parche 0009), un rechazo de handshake no lleva return_code.
    let line = "error id=530 msg=client\\shas\\sreached\\shis\\sjoin\\sattempt\\slimit";
    let msg = parse_s2c(&s2c_packet(line.as_bytes())).expect("530 debe estar en la tabla");

    let parts = error_parts(msg);
    assert_eq!(parts.len(), 1, "una sola parte para una respuesta simple");
    let (id, message, return_code, extra) = &parts[0];
    assert_eq!(
        id,
        &TsError::ClientJoinRateLimitReached,
        "el id 530 debe resolver a la fila del parche 0010"
    );
    assert_eq!(message, "client has reached his join attempt limit");
    assert_eq!(
        return_code, &None,
        "un rechazo de handshake no lleva return_code"
    );
    assert!(extra.is_none());
}

#[test]
fn unknown_s2c_command_yields_unknown_command() {
    // Parche 0005: su premisa es que estas líneas fallan con EXACTAMENTE
    // ParseError::UnknownCommand, el variante que el parche degrada a debug
    // (sin warning). Que la conexión sigue viva tras recibirlas está probado
    // en vivo en Fase 0 (spikes/phase0: cada conexión recibe
    // notifybroadcastvideo de TeaSpeak).
    let line = "notifybroadcastvideo clid=1 layout=0";
    match parse_s2c(&s2c_packet(line.as_bytes())) {
        Err(ParseError::UnknownCommand(name)) => {
            assert_eq!(name, "notifybroadcastvideo");
        }
        other => panic!("debe fallar solo como UnknownCommand, llegó {other:?}"),
    }
}

#[test]
fn tea_speak_fixture_with_missing_optional_fields_roundtrips() {
    // Fixture cruda TeaSpeak de Fase 0 (modo teaspeak, byte-fiel): el parser
    // del fork la tolera con campos opcionales AUSENTES (`channel_topic`,
    // `channel_name_phonetic` llegan sin `=`), separa bien y el roundtrip
    // parse→serializa es byte-idéntico al cable.
    let line = fixture_line("channellist.txt");
    let (name, parser) = CommandParser::new(line.as_bytes());
    assert_eq!(name, b"channellist");

    // Una sola parte, y los campos opcionales ausentes (`channel_topic`,
    // `channel_name_phonetic` sin `=`) existen como argumentos de valor vacío.
    let mut parts = 1usize;
    let mut flag_only_args = 0usize;
    let mut topic_empty = false;
    let mut phonetic_empty = false;
    for item in parser {
        match item {
            CommandItem::NextCommand => parts += 1,
            CommandItem::Argument(arg) => {
                if arg.value().get_raw().is_empty() {
                    flag_only_args += 1;
                }
                match arg.name() {
                    b"channel_topic" => {
                        topic_empty = arg.value().get_str().unwrap().is_empty();
                    }
                    b"channel_name_phonetic" => {
                        phonetic_empty = arg.value().get_str().unwrap().is_empty();
                    }
                    _ => {}
                }
            }
        }
    }
    assert_eq!(
        parts, 1,
        "la primera respuesta de channellist es una sola parte"
    );
    assert_eq!(
        flag_only_args, 2,
        "solo channel_topic y channel_name_phonetic llegan sin valor"
    );
    assert!(topic_empty && phonetic_empty);

    // Roundtrip byte-fiel: reconstruir desde lo parseado devuelve la línea
    // original del cable (la condición que exige D6 para procesar el wire).
    let (name, parser) = CommandParser::new(line.as_bytes());
    assert_eq!(rebuild(name, parser), line);
}

#[test]
fn plain_response_without_declaration_needs_raw_events() {
    // Parche 0008 (premisa): TeaSpeak responde cosas sin declaración alguna,
    // p. ej. `version …` (fixture cruda de Fase 0). El parser de bajo nivel
    // lo tolera con nombre de comando VACÍO y 4 argumentos — exactamente el
    // material que StreamItem::RawCommand entrega a bed-conn (la emisión del
    // evento en sí está probada en vivo, spikes/phase0).
    let line = fixture_line("version_response.txt");
    let (name, parser) = CommandParser::new(line.as_bytes());
    assert!(
        name.is_empty(),
        "la respuesta plana no trae nombre de comando"
    );

    let mut args = Vec::new();
    for item in parser {
        if let CommandItem::Argument(arg) = item {
            args.push((
                String::from_utf8(arg.name().to_vec()).unwrap(),
                arg.value().get_str().unwrap().into_owned(),
            ));
        }
    }
    assert_eq!(
        args,
        vec![
            ("version".to_string(), "1.5.6".to_string()),
            ("build_count".to_string(), "0".to_string()),
            ("build".to_string(), "1622030009".to_string()),
            ("platform".to_string(), "Linux".to_string()),
        ]
    );
}

#[test]
fn connect_options_expose_fork_flags() {
    // Parches 0003 + 0008: la superficie API del fork que usa bed-conn
    // (teaspeak_client por perfil D4, raw_command_events para veredictos
    // desde la línea error cruda). Defaults desactivados; el builder activa
    // cada uno. Si una actualización del upstream pierde los parches, este
    // test falla antes que el código de bed-conn.
    let options = tsclientlib::Connection::build("127.0.0.1:9987");
    assert!(!options.get_teaspeak_client());
    assert!(!options.get_raw_command_events());

    let options = options.teaspeak_client(true).raw_command_events(true);
    assert!(options.get_teaspeak_client());
    assert!(options.get_raw_command_events());
}
