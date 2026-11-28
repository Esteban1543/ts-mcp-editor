//! Artifacts de la tarea 0.4: `caps_<modo>.json` (evidencia), la lista de
//! permisos viva por modo, los fixtures crudos para Fase 1/2 y los docs
//! `capabilities.md` / `mode-comparison.md` (regenerados con TODOS los
//! `caps_*.json` disponibles).

use std::fs;
use std::path::Path;

use super::json::Json;
use super::{CapsRun, TEST_PREFIX, Verdict};
use crate::caps::json::Json as J;

const CAPS_DIR: &str = ".data/phase0";
const LIVE_DIR: &str = "data/live";
const DOCS_DIR: &str = "docs";
const FIXTURES_DIR: &str = "crates/bed-conn/tests/fixtures";

/// Escribe todos los artifacts de esta ejecución.
pub(crate) fn write_all(run: &CapsRun) -> Result<(), String> {
    let mode = run.client_mode.name();
    let caps_path = format!("{CAPS_DIR}/caps_{mode}.json");
    write_file(&caps_path, &run_to_json(run).to_pretty())?;
    eprintln!("[caps] escrito {caps_path}");

    // Lista de permisos viva de ESTE modo.
    let pl_path = format!("{LIVE_DIR}/permissionlist_1.5.6_{mode}.json");
    write_file(&pl_path, &permissionlist_to_json(run).to_pretty())?;
    eprintln!("[caps] escrito {pl_path}");

    // Fixtures crudos (redactados) de ESTE modo.
    let fixtures = collect_fixtures(run);
    for (name, lines) in &fixtures {
        let suffix = if run.client_mode == crate::ClientMode::Teaspeak {
            String::new()
        } else {
            "_ts3".into()
        };
        let path = format!("{FIXTURES_DIR}/{name}{suffix}.txt");
        write_file(&path, &render_fixture(name, run, lines))?;
    }
    eprintln!(
        "[caps] fixtures escritos en {FIXTURES_DIR} ({} familias, modo {mode})",
        fixtures.len()
    );

    // Docs: regenerados con todos los caps_*.json disponibles.
    write_capabilities_doc(run)?;
    write_mode_comparison_doc(run)?;
    Ok(())
}

// ---------- helpers de FS ----------

fn write_file(path: &str, content: &str) -> Result<(), String> {
    let path = Path::new(path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("creando {}: {e}", parent.display()))?;
    }
    fs::write(path, content).map_err(|e| format!("escribiendo {}: {e}", path.display()))
}

fn read_file(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

// ---------- caps_<modo>.json ----------

fn run_to_json(run: &CapsRun) -> Json {
    let records: Vec<Json> = run
        .records
        .iter()
        .map(|r| {
            J::Obj(vec![
                ("family".into(), J::str(r.family)),
                ("label".into(), J::str(r.label.clone())),
                ("cmd".into(), J::str(r.cmd.clone())),
                ("verdict".into(), verdict_to_json(&r.verdict)),
                (
                    "response".into(),
                    J::Arr(r.response.iter().map(|l| J::str(l.clone())).collect()),
                ),
                (
                    "notes".into(),
                    J::Arr(r.notes.iter().map(|n| J::str(n.clone())).collect()),
                ),
            ])
        })
        .collect();

    let burst_flags = burst_flags(run);
    Json::Obj(vec![
        ("client_mode".into(), J::str(run.client_mode.name())),
        ("server_version".into(), J::str(run.server_version.clone())),
        ("captured_at".into(), J::num(run.captured_at as f64)),
        ("test_prefix".into(), J::str(TEST_PREFIX)),
        ("records".into(), J::Arr(records)),
        (
            "permissionlist".into(),
            J::Obj(vec![
                (
                    "count".into(),
                    J::num(run.permissionlist.perms.len() as f64),
                ),
                (
                    "notify_count".into(),
                    J::num(run.permissionlist.notify_count as f64),
                ),
                (
                    "boundaries".into(),
                    J::Arr(
                        run.permissionlist
                            .boundaries
                            .iter()
                            .map(|b| J::num(*b as f64))
                            .collect(),
                    ),
                ),
                (
                    "perm_names".into(),
                    J::Arr(
                        run.permissionlist
                            .perms
                            .iter()
                            .map(|p| J::str(p.name.clone()))
                            .collect(),
                    ),
                ),
            ]),
        ),
        ("connect_burst_flags".into(), burst_flags),
        ("antiflood".into(), antiflood_to_json(run)),
        ("ip_limit".into(), ip_limit_to_json(run)),
        (
            "cleanup".into(),
            J::Obj(vec![
                (
                    "deleted".into(),
                    J::Arr(
                        run.cleanup
                            .deleted
                            .iter()
                            .map(|d| J::str(d.clone()))
                            .collect(),
                    ),
                ),
                (
                    "final_scans".into(),
                    J::Arr(
                        run.cleanup
                            .final_scans
                            .iter()
                            .map(|(what, leftovers)| {
                                J::Obj(vec![
                                    ("what".into(), J::str(what.clone())),
                                    (
                                        "leftovers".into(),
                                        J::Arr(
                                            leftovers.iter().map(|l| J::str(l.clone())).collect(),
                                        ),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
                ("clean".into(), J::Bool(run.cleanup.clean)),
            ]),
        ),
    ])
}

fn verdict_to_json(v: &Verdict) -> Json {
    match v {
        Verdict::Ok => J::str("OK"),
        Verdict::Timeout => J::str("TIMEOUT"),
        Verdict::Error {
            id,
            name,
            msg,
            extra,
            failed_permid,
        } => J::Obj(vec![
            ("id".into(), J::num(*id as f64)),
            match name {
                Some(n) => ("name".into(), J::str(n.clone())),
                None => ("name".into(), J::Null),
            },
            match msg {
                Some(m) => ("msg".into(), J::str(m.clone())),
                None => ("msg".into(), J::Null),
            },
            match extra {
                Some(x) => ("extra_msg".into(), J::str(x.clone())),
                None => ("extra_msg".into(), J::Null),
            },
            match failed_permid {
                Some(p) => ("failed_permid".into(), J::num(*p as f64)),
                None => ("failed_permid".into(), J::Null),
            },
        ]),
    }
}

/// Banderas del burst de conexión (comparación de modos).
fn burst_flags(run: &CapsRun) -> Json {
    let burst = &run.connect_burst;
    let has_client_type_exact = burst.iter().any(|l| l.contains("client_type_exact"));
    // Campos extra de TeaSpeak en channellist (no existen en TS3).
    let extras = [
        "channel_last_left",
        "channel_created_at",
        "channel_created_by",
        "channel_conversation_history_length",
        "channel_conversation_mode",
        "channel_sidebar_mode",
    ];
    let present: Vec<Json> = extras
        .iter()
        .filter(|f| {
            burst
                .iter()
                .any(|l| l.starts_with("channellist ") && l.contains(*f))
        })
        .map(|f| J::str(*f))
        .collect();
    let has_notifyclientinfo = run
        .records
        .iter()
        .any(|r| r.response.iter().any(|l| l.starts_with("notifyclientinfo")));
    let has_channellistentries = burst
        .iter()
        .chain(run.records.iter().flat_map(|r| r.response.iter()))
        .any(|l| l.contains("channellistentries"));
    J::Obj(vec![
        ("client_type_exact".into(), J::Bool(has_client_type_exact)),
        ("channellist_extra_fields".into(), J::Arr(present)),
        (
            "notifyclientinfo_response".into(),
            J::Bool(has_notifyclientinfo),
        ),
        (
            "channellistentries_seen".into(),
            J::Bool(has_channellistentries),
        ),
    ])
}

fn antiflood_to_json(run: &CapsRun) -> Json {
    let Some(a) = &run.antiflood else {
        return J::Null;
    };
    J::Obj(vec![
        ("role".into(), J::str(a.role.clone())),
        ("rate_reached".into(), J::num(a.rate_reached)),
        ("commands_sent".into(), J::num(a.commands_sent as f64)),
        (
            "first_error".into(),
            match &a.first_error {
                Some(v) => verdict_to_json(v),
                None => J::Null,
            },
        ),
        match &a.error_line {
            Some(l) => ("error_line".into(), J::str(l.clone())),
            None => ("error_line".into(), J::Null),
        },
        ("connection_killed".into(), J::Bool(a.connection_killed)),
        match a.recovered {
            Some(r) => ("recovered".into(), J::Bool(r)),
            None => ("recovered".into(), J::Null),
        },
        (
            "server_settings".into(),
            J::Arr(
                a.server_settings
                    .iter()
                    .map(|(k, v)| {
                        J::Obj(vec![
                            ("k".into(), J::str(k.clone())),
                            ("v".into(), J::str(v.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "phases".into(),
            J::Arr(
                a.phases
                    .iter()
                    .map(|(rate, sent)| J::Arr(vec![J::num(*rate), J::num(*sent as f64)]))
                    .collect(),
            ),
        ),
    ])
}

fn ip_limit_to_json(run: &CapsRun) -> Json {
    let Some(k) = &run.ip_limit else {
        return J::Null;
    };
    J::Obj(vec![
        ("sequential_ok".into(), J::num(k.sequential_ok as f64)),
        ("sequential_tries".into(), J::num(k.sequential_tries as f64)),
        ("burst_ok".into(), J::num(k.burst_ok as f64)),
        ("burst_tries".into(), J::num(k.burst_tries as f64)),
        match &k.rejection {
            Some((id, msg, line)) => (
                "rejection".into(),
                J::Obj(vec![
                    ("id".into(), J::num(*id as f64)),
                    ("msg".into(), J::str(msg.clone())),
                    ("line".into(), J::str(line.clone())),
                ]),
            ),
            None => ("rejection".into(), J::Null),
        },
        (
            "notes".into(),
            J::Arr(k.notes.iter().map(|n| J::str(n.clone())).collect()),
        ),
    ])
}

// ---------- data/live/permissionlist_<modo>.json ----------

/// pub(crate): la tarea 0.4R la reutiliza para escribir las capturas del
/// servidor REAL (misma forma de JSON, nombre de archivo con la versión
/// real sanitizada).
pub(crate) fn permissionlist_to_json(run: &CapsRun) -> Json {
    let pl = &run.permissionlist;
    let boundaries: Vec<Json> = pl.boundaries.iter().map(|b| J::num(*b as f64)).collect();
    let perms: Vec<Json> = pl
        .perms
        .iter()
        .map(|p| {
            let mut fields = vec![("name".into(), J::str(p.name.clone()))];
            fields.push(match p.id {
                Some(id) => ("id".into(), J::num(id as f64)),
                None => ("id".into(), J::Null),
            });
            // Categoría: el límite de grupo más cercano por encima del id
            // (semántica group_id_end) si el server manda permid.
            if let Some(id) = p.id {
                let cat = pl
                    .boundaries
                    .iter()
                    .copied()
                    .filter(|b| *b >= id)
                    .min()
                    .map(|b| J::num(b as f64))
                    .unwrap_or(J::Null);
                fields.push(("group_id_end".into(), cat));
            } else {
                fields.push(("group_id_end".into(), J::Null));
            }
            fields.push(("description".into(), J::str(p.description.clone())));
            J::Obj(fields)
        })
        .collect();
    J::Obj(vec![
        ("server_version".into(), J::str(run.server_version.clone())),
        ("client_mode".into(), J::str(run.client_mode.name())),
        ("captured_at".into(), J::num(run.captured_at as f64)),
        (
            "source".into(),
            J::str("permissionlist en vivo (protocolo de cliente)"),
        ),
        ("total_permissions".into(), J::num(pl.perms.len() as f64)),
        (
            "notifypermissionlist_commands".into(),
            J::num(pl.notify_count as f64),
        ),
        ("group_boundaries".into(), J::Arr(boundaries)),
        ("permissions".into(), J::Arr(perms)),
    ])
}

// ---------- fixtures ----------

/// Recolecta una línea representativa por familia de notificación
/// (redactada al escribir). Devuelve (nombre de fixture, líneas).
fn collect_fixtures(run: &CapsRun) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    let find = |label_prefix: &str| -> Option<Vec<String>> {
        run.records
            .iter()
            .find(|r| r.label.starts_with(label_prefix))
            .map(|r| r.response.clone())
    };

    // channellist: las notificaciones reales del burst de conexión (el
    // comando explícito `channellist` NO existe en TeaSpeak → error 256,
    // fixture propio abajo).
    let burst: Vec<String> = run
        .connect_burst
        .iter()
        .filter(|l| l.starts_with("channellist ") || l.starts_with("channellistfinished"))
        .cloned()
        .collect();
    if !burst.is_empty() {
        out.push(("channellist".into(), burst));
    }
    if let Some(lines) = find("channellist (listado explícito)") {
        out.push(("error_256_command_not_found_channellist".into(), lines));
    }
    for (name, label) in [
        ("servergrouplist", "servergrouplist (listado explícito)"),
        ("channelgrouplist", "channelgrouplist (listado explícito)"),
        (
            "servergrouppermlist",
            "servergrouppermlist -permsid (tras lote)",
        ),
        ("channelgrouppermlist", "channelgrouppermlist -permsid"),
        ("channelpermlist", "channelpermlist -permsid"),
        ("channelclientpermlist", "channelclientpermlist -permsid"),
        ("clientpermlist", "clientpermlist -permsid"),
        ("permget", "permget (permsid)"),
        ("permfind", "permfind (permsid"),
        ("permoverview", "permoverview (permsid)"),
        ("tokenlist", "tokenlist"),
        (
            "notifyservergroupsbyclientid",
            "servergroupsbyclientid (verifica",
        ),
        ("notifychannelsubscribed", "channelsubscribeall"),
        ("clientinfo_notifyclientinfo", "clientinfo (respuesta"),
        ("version_response", "version (comando barato"),
    ] {
        if let Some(lines) = find(label) {
            out.push((name.into(), lines));
        }
    }

    // notificaciones del movimiento (L): el registro auxiliar.
    if let Some(lines) = find("(notificaciones tras clientmove)") {
        out.push(("notifycliententerview".into(), lines));
    }

    // permissionlist chunk: 3 líneas incluida un límite de grupo.
    let pl = &run.permissionlist;
    if !pl.lines.is_empty() {
        let mut chunk: Vec<String> = Vec::new();
        let mut have_boundary = false;
        for line in &pl.lines {
            if line.contains("group_id_end=") && !have_boundary {
                chunk.push(line.clone());
                have_boundary = true;
            } else if !line.contains("group_id_end=") && chunk.len() < 3 {
                chunk.push(line.clone());
            }
            if chunk.len() >= 4 {
                break;
            }
        }
        if !chunk.is_empty() {
            out.push(("permissionlist_chunk".into(), chunk));
        }
    }

    // Errores representativos.
    let error_of = |family: &str, label_prefix: &str| -> Option<String> {
        run.records
            .iter()
            .find(|r| r.family.contains(family) && r.label.starts_with(label_prefix))
            .and_then(|r| r.response.iter().find(|l| l.starts_with("error ")).cloned())
    };
    if let Some(e) = error_of("I.", "guest: channelcreate") {
        out.push(("error_2568_insufficient_permissions".into(), vec![e]));
    }
    if let Some(e) = error_of("E.", "privilegekeyuse (re-uso") {
        out.push(("error_3857_token_use_limit".into(), vec![e]));
    }
    if let Some(a) = &run.antiflood
        && let Some(line) = &a.error_line
    {
        out.push(("error_flood".into(), vec![line.clone()]));
    }
    // Rechazos de conexión por límite de clones (521): throwaway/guest-neg/K.
    if let Some(line) = run
        .records
        .iter()
        .flat_map(|r| r.response.iter())
        .find(|l| l.starts_with("error id=521"))
        .cloned()
    {
        out.push(("error_521_too_many_clones".into(), vec![line]));
    }
    out
}

fn render_fixture(name: &str, run: &CapsRun, lines: &[String]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# fixture: {name} · mode: {} · server: {} (tarea 0.4)\n",
        run.client_mode.name(),
        run.server_version
    ));
    out.push_str("# redacted: token= / UIDs / IPs → REDACTED; estructura byte-fiel al cable\n");
    for line in lines {
        // Ya vienen redactadas de los registros; la cinta cruda de
        // permissionlist/burst no: se redacta aquí.
        out.push_str(&super::redact::redact_line(line));
        out.push('\n');
    }
    out
}

// ---------- docs ----------

/// Registro leído de un caps_*.json (propio o de otra ejecución).
#[derive(Clone, Debug, Default)]
struct RecView {
    family: String,
    label: String,
    cmd: String,
    verdict: String,
    response: Vec<String>,
    notes: Vec<String>,
}

fn load_caps_json(mode: &str) -> Option<Json> {
    read_file(&format!("{CAPS_DIR}/caps_{mode}.json")).and_then(|t| Json::parse(&t).ok())
}

fn records_of(json: &Json) -> Vec<RecView> {
    let Some(arr) = json.get("records").and_then(|r| r.as_arr()) else {
        return Vec::new();
    };
    arr.iter()
        .map(|r| {
            let verdict = match r.get("verdict") {
                Some(J::Str(s)) => verdict_label_of(s, None, None, None),
                Some(obj @ J::Obj(_)) => verdict_label_of(
                    "ERROR",
                    obj.get("id").and_then(|v| v.as_f64()).map(|v| v as u64),
                    obj.get("failed_permid")
                        .and_then(|v| v.as_f64())
                        .map(|v| v as u32),
                    obj.get("msg").and_then(|v| v.as_str()),
                ),
                _ => "?".into(),
            };
            RecView {
                family: r
                    .get("family")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .into(),
                label: r.get("label").and_then(|v| v.as_str()).unwrap_or("").into(),
                cmd: r.get("cmd").and_then(|v| v.as_str()).unwrap_or("").into(),
                verdict,
                response: vstrs(r.get("response")),
                notes: vstrs(r.get("notes")),
            }
        })
        .collect()
}

fn vstrs(v: Option<&Json>) -> Vec<String> {
    v.and_then(|v| v.as_arr())
        .map(|a| {
            a.iter()
                .filter_map(|i| i.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// Línea de respuesta para el DOC: las líneas muy largas (el
/// `permissionlist` entero llega en UNA línea de ~30 KB) se truncan — la
/// evidencia completa y byte-fiel vive en `caps_<modo>.json` y en los
/// fixtures.
fn doc_line(line: &str) -> String {
    const MAX: usize = 600;
    if line.chars().count() <= MAX {
        return line.to_string();
    }
    let head: String = line.chars().take(500).collect();
    let rest = line.chars().count() - 500;
    format!("{head}…(+{rest} chars truncados para el doc; línea completa en caps_<modo>.json)")
}

fn verdict_label_of(
    kind: &str,
    id: Option<u64>,
    failed_permid: Option<u32>,
    msg: Option<&str>,
) -> String {
    if kind == "OK" {
        return "OK".into();
    }
    if kind == "TIMEOUT" {
        return "TIMEOUT".into();
    }
    let id = id.unwrap_or(0);
    if id == 256 {
        return "UNSUPPORTED".into();
    }
    let perm = failed_permid
        .map(|p| format!(" failed_permid={p}"))
        .unwrap_or_default();
    let msg = msg.map(|m| format!(" msg={m:?}")).unwrap_or_default();
    format!("ERROR({id}){perm}{msg}")
}

fn write_capabilities_doc(run: &CapsRun) -> Result<(), String> {
    let other_mode = if run.client_mode == crate::ClientMode::Teaspeak {
        "ts3"
    } else {
        "teaspeak"
    };
    let other = load_caps_json(other_mode);
    let mine = run_to_json(run);
    let mine_recs = records_of(&mine);
    let other_recs = other.as_ref().map(records_of).unwrap_or_default();

    // Unión ordenada de (familia, etiqueta) con el veredicto por modo.
    let mut rows: Vec<(String, String, Option<RecView>, Option<RecView>)> = Vec::new();
    let push = |rec: RecView,
                which: usize,
                rows: &mut Vec<(String, String, Option<RecView>, Option<RecView>)>| {
        if let Some(existing) = rows
            .iter_mut()
            .find(|(f, l, _, _)| *f == rec.family && *l == rec.label)
        {
            if which == 0 {
                existing.2 = Some(rec);
            } else {
                existing.3 = Some(rec);
            }
        } else {
            let row = (rec.family.clone(), rec.label.clone(), None, None);
            rows.push(row);
            let idx = rows.len() - 1;
            if which == 0 {
                rows[idx].2 = Some(rec);
            } else {
                rows[idx].3 = Some(rec);
            }
        }
    };
    for rec in &mine_recs {
        push(rec.clone(), 0, &mut rows);
    }
    for rec in &other_recs {
        push(rec.clone(), 1, &mut rows);
    }

    let mut doc = String::new();
    doc.push_str("# Matriz de capacidades — TeaSpeak 1.5.6 local (tarea 0.4)\n\n");
    doc.push_str(&format!(
        "Servidor: **{}** · fixture Docker local (teaspeak:9987). Fuente de evidencia: \
         `./.data/phase0/caps_<modo>.json` (comandos y respuestas crudas, REDACTADOS: \
         token/UID/IP).\n\n",
        run.server_version
    ));
    doc.push_str(&format!(
        "Modos ejecutados: **{}** (esta ejecución){}.\n\n",
        run.client_mode.name(),
        if other.is_some() {
            format!(" y **{other_mode}** (caps_{other_mode}.json)")
        } else {
            format!(
                " (sin caps_{other_mode}.json: ejecuta `--mode caps --client-mode {other_mode}`)"
            )
        }
    ));
    doc.push_str(&format!(
        "Disciplina: toda entidad creada lleva el prefijo `{TEST_PREFIX}`; el runner \
         rechaza en código (guard) cualquier escritura fuera de regla; al final se \
         verificó con listados frescos que quedaban **{}** entidades `{TEST_PREFIX}`.\n\n",
        if run.cleanup.clean {
            "0"
        } else {
            "≠0 (ERROR)"
        }
    ));

    // Resumen por familia.
    doc.push_str("## Veredicto por familia\n\n");
    doc.push_str("| Familia | teaspeak | ts3 |\n|---|---|---|\n");
    let mut families: Vec<String> = Vec::new();
    for (f, _, _, _) in &rows {
        if !families.contains(f) {
            families.push(f.clone());
        }
    }
    let summarize = |recs: &[RecView], family: &str| -> String {
        let fam_recs: Vec<&RecView> = recs.iter().filter(|r| r.family == family).collect();
        if fam_recs.is_empty() {
            return "—".into();
        }
        let ok = fam_recs.iter().filter(|r| r.verdict == "OK").count();
        let unsupported = fam_recs
            .iter()
            .filter(|r| r.verdict == "UNSUPPORTED")
            .count();
        let errors = fam_recs.len() - ok - unsupported;
        if errors == 0 && unsupported == 0 {
            format!("{ok} OK")
        } else {
            format!("{ok} OK · {errors} ERROR · {unsupported} UNSUP")
        }
    };
    for f in &families {
        let mine_sum = summarize(&mine_recs, f);
        let other_sum = if other.is_some() {
            summarize(&other_recs, f)
        } else {
            "—".into()
        };
        let (t, s) = if run.client_mode == crate::ClientMode::Teaspeak {
            (mine_sum, other_sum)
        } else {
            (other_sum, mine_sum)
        };
        doc.push_str(&format!("| {f} | {t} | {s} |\n"));
    }
    doc.push('\n');

    // Detalle por familia y comando.
    doc.push_str("## Detalle por familia y comando\n\n");
    let mut current_family = String::new();
    for (family, label, mine_rec, other_rec) in &rows {
        if family != &current_family {
            doc.push_str(&format!("### {family}\n\n"));
            current_family = family.clone();
        }
        doc.push_str(&format!("#### {label}\n\n"));
        for (mode_name, rec) in [
            (
                "teaspeak",
                if run.client_mode == crate::ClientMode::Teaspeak {
                    mine_rec
                } else {
                    other_rec
                },
            ),
            (
                "ts3",
                if run.client_mode == crate::ClientMode::Teaspeak {
                    other_rec
                } else {
                    mine_rec
                },
            ),
        ] {
            let Some(rec) = rec else {
                continue;
            };
            doc.push_str(&format!("**{mode_name}** → `{}`\n", rec.verdict));
            if !rec.cmd.is_empty() {
                doc.push_str(&format!("\n```text\n{}\n```\n", rec.cmd));
            }
            if !rec.response.is_empty() {
                doc.push_str("\n```text\n");
                for line in &rec.response {
                    doc.push_str(&doc_line(line));
                    doc.push('\n');
                }
                doc.push_str("```\n");
            }
            for n in &rec.notes {
                doc.push_str(&format!("\n- nota: {n}\n"));
            }
        }
        doc.push('\n');
    }

    // Antiflood + IP limit + negativas (resumen completo).
    if let Some(a) = &run.antiflood {
        doc.push_str("## J. Antiflood (medición, modo teaspeak)\n\n");
        doc.push_str(&format!(
            "- rol saturado: **{}** · tasa alcanzada: **{} cmd/s** · comandos: {}\n",
            a.role, a.rate_reached, a.commands_sent
        ));
        doc.push_str(&format!(
            "- primer error: `{}`\n",
            a.first_error
                .as_ref()
                .map(|v| v.label())
                .unwrap_or_else(|| "ninguno".into())
        ));
        if let Some(line) = &a.error_line {
            doc.push_str(&format!("- línea cruda: `{line}`\n"));
        }
        doc.push_str(&format!(
            "- ¿conexión muerta?: **{}** · ¿recuperada tras esperar?: **{:?}**\n",
            a.connection_killed, a.recovered
        ));
        if !a.server_settings.is_empty() {
            let s: Vec<String> = a
                .server_settings
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            doc.push_str(&format!(
                "- ajustes del server (serverinfo): {}\n",
                s.join(" ")
            ));
        }
        let phases: Vec<String> = a
            .phases
            .iter()
            .map(|(r, n)| format!("{r} cmd/s → {n}"))
            .collect();
        doc.push_str(&format!("- fases: {}\n", phases.join("; ")));
        doc.push('\n');
    }
    if let Some(k) = &run.ip_limit {
        doc.push_str("## K. Límite de conexiones por IP (medición, modo teaspeak)\n\n");
        doc.push_str(&format!(
            "- secuenciales abiertas: **{}/{}** · burst concurrente abierto: **{}/{}**\n",
            k.sequential_ok, k.sequential_tries, k.burst_ok, k.burst_tries
        ));
        match &k.rejection {
            Some((id, msg, line)) => {
                doc.push_str(&format!(
                    "- primer rechazo: id=**{id}** msg=`{msg}`\n  - línea: `{line}`\n"
                ));
            }
            None => doc.push_str(
                "- rechazo del K: ninguno explícito (los fallos del burst fueron \
                              `InitserverTimeout` sin línea `error`; ver notas)\n",
            ),
        }
        // K2: ventana del límite de clones (error 521) — resumen compacto.
        let k2: Vec<&super::CmdRecord> = run
            .records
            .iter()
            .filter(|r| r.family == "K. IP limit")
            .collect();
        let refused: Vec<&str> = k2
            .iter()
            .filter(|r| r.label.contains("RECHAZADO"))
            .map(|r| r.label.as_str())
            .collect();
        let accepted: Vec<&str> = k2
            .iter()
            .filter(|r| r.label.contains("ACEPTADO"))
            .map(|r| r.label.as_str())
            .collect();
        if let Some(first_521) = k2
            .iter()
            .flat_map(|r| r.response.iter())
            .find(|l| l.starts_with("error id=521"))
        {
            doc.push_str(&format!(
                "- K2 (ventana de clones): el server rechaza conexiones invitado \
                 co-IP recientes con `{first_521}`\n"
            ));
        }
        if !refused.is_empty() || !accepted.is_empty() {
            doc.push_str(&format!(
                "  - rechazados: {}; aceptados: {}\n",
                refused.join("; "),
                accepted.join("; ")
            ));
        }
        for n in &k.notes {
            doc.push_str(&format!("- nota: {n}\n"));
        }
        doc.push('\n');
    }

    // Limpieza.
    doc.push_str("## Limpieza y verificación final\n\n");
    doc.push_str(&format!(
        "- entidades `[mcp-test]` borradas: {}\n",
        run.cleanup.deleted.len()
    ));
    for (what, leftovers) in &run.cleanup.final_scans {
        doc.push_str(&format!(
            "- `{what}` → {} restantes `{}`\n",
            leftovers.len(),
            TEST_PREFIX
        ));
        for l in leftovers {
            doc.push_str(&format!("    - {l}\n"));
        }
    }
    doc.push_str(&format!(
        "- **veredicto: {}**\n",
        if run.cleanup.clean {
            "cero [mcp-test]"
        } else {
            "HAY RESTOS [mcp-test]"
        }
    ));
    write_file(&format!("{DOCS_DIR}/capabilities.md"), &doc)?;
    eprintln!("[caps] escrito {DOCS_DIR}/capabilities.md");
    Ok(())
}

fn write_mode_comparison_doc(_run: &CapsRun) -> Result<(), String> {
    let modes = ["teaspeak", "ts3"];
    let mut lists: Vec<(String, Json)> = Vec::new();
    for m in modes {
        if let Some(json) = read_file(&format!("{LIVE_DIR}/permissionlist_1.5.6_{m}.json"))
            .and_then(|t| Json::parse(&t).ok())
        {
            lists.push((m.into(), json));
        }
    }

    let mut doc = String::new();
    doc.push_str("# Comparación de modos de cliente — TeaSpeak 1.5.6 (tarea 0.4)\n\n");
    doc.push_str(
        "Pregunta que decide el GO de 0.5: **¿el modo `ts3` ve o escribe menos \
                  permisos que el modo `teaspeak`?**\n\n",
    );

    // permissionlist por modo.
    doc.push_str("## `permissionlist` por modo\n\n");
    doc.push_str(
        "| modo | permisos | notify-permissionlist | límites group_id_end |\n|---|---|---|---|\n",
    );
    let mut names_by_mode: Vec<(String, Vec<String>)> = Vec::new();
    for (m, json) in &lists {
        let count = json
            .get("total_permissions")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let notify = json
            .get("notifypermissionlist_commands")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let boundaries = vstrs(json.get("group_boundaries")).len().max(
            json.get("group_boundaries")
                .and_then(|v| v.as_arr())
                .map(|a| a.len())
                .unwrap_or(0),
        );
        doc.push_str(&format!(
            "| {m} | {} | {} | {boundaries} |\n",
            count as u64, notify as u64
        ));
        let names: Vec<String> = json
            .get("permissions")
            .and_then(|v| v.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|p| {
                        p.get("name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        names_by_mode.push((m.clone(), names));
    }
    doc.push('\n');

    // Diferencia de conjuntos con nombres NORMALIZADOS: el modo cambia la
    // GRAFía de 43 nombres (U+0332 insertado), no el conjunto.
    if names_by_mode.len() == 2 {
        let (m1, n1) = &names_by_mode[0];
        let (m2, n2) = &names_by_mode[1];
        let s1: std::collections::HashSet<String> = n1
            .iter()
            .map(|n| super::redact::normalize_permsid(n))
            .collect();
        let s2: std::collections::HashSet<String> = n2
            .iter()
            .map(|n| super::redact::normalize_permsid(n))
            .collect();
        let only1: Vec<&String> = n1
            .iter()
            .filter(|n| !s2.contains(&super::redact::normalize_permsid(n)))
            .collect();
        let only2: Vec<&String> = n2
            .iter()
            .filter(|n| !s1.contains(&super::redact::normalize_permsid(n)))
            .collect();
        doc.push_str("### Permisos presentes en un modo y no en el otro\n\n");
        doc.push_str(
            "(comparación con nombres normalizados: TeaSpeak 1.5.6 mapea los nombres \
                          por tipo de cliente y en modo `ts3` devuelve 43 de ellos con un carácter \
                          invisible U+0332 insertado; la escritura con el nombre limpio funciona \
                          igual — ver la sección de grafía)\n\n",
        );
        if only1.is_empty() && only2.is_empty() {
            doc.push_str(
                "**Ninguno**: los conjuntos son idénticos (mismo servidor, \
                          mismo `permissionlist`; el modo de cliente no cambia el catálogo, solo \
                          la grafía de 43 nombres).\n\n",
            );
        } else {
            doc.push_str(&format!("Solo en `{}` ({}):\n", m1, only1.len()));
            for n in only1 {
                doc.push_str(&format!("- {}\n", n));
            }
            doc.push_str(&format!("\nSolo en `{}` ({}):\n", m2, only2.len()));
            for n in only2 {
                doc.push_str(&format!("- {}\n", n));
            }
            doc.push('\n');
        }

        // Diferencias de GRAFÍA crudas (la prueba del mapeo por modo).
        let raw1: std::collections::HashSet<&String> = n1.iter().collect();
        let raw_diffs: Vec<String> = n2.iter().filter(|n| !raw1.contains(*n)).cloned().collect();
        if !raw_diffs.is_empty() {
            doc.push_str(&format!(
                "### Nombres que difieren en la GRAFÍA entre modos ({} de {} en `{}`)\n\n",
                raw_diffs.len(),
                n2.len(),
                m2
            ));
            doc.push_str(
                "En `ts3` llegan con un U+0332 (COMBINING LOW LINE) insertado e idénticos \
                          (limpios) en `teaspeak` — fuente: `permission_mapping.txt` del server \
                          (resources/permission_mapping.txt, grupo 0=TS3). Fase 1/2 debe \
                          normalizar (quitar U+0332) antes de comparar o indexar:\n\n",
            );
            for n in raw_diffs.iter().take(50) {
                doc.push_str(&format!("- `{}`\n", n.replace('\u{0332}', "")));
            }
            doc.push('\n');
        }
    } else {
        doc.push_str(&format!(
            "_(solo hay captura del modo {}; ejecuta `--mode caps --client-mode {}` para \
             completar la comparación)_\n\n",
            names_by_mode
                .first()
                .map(|(m, _)| m.as_str())
                .unwrap_or("?"),
            if names_by_mode.first().is_some_and(|(m, _)| m == "teaspeak") {
                "ts3"
            } else {
                "teaspeak"
            }
        ));
    }

    // Permisos exclusivos TeaSpeak: lectura/escritura por modo (matriz H).
    doc.push_str(
        "## Permisos exclusivos de TeaSpeak: ¿legibles y escribibles por modo? (matriz H)\n\n",
    );
    doc.push_str("| permiso | escribir (addperm) | leer (-permsid) | borrar | modo |\n|---|---|---|---|---|\n");
    const EXCLUSIVE: [&str; 5] = [
        "b_client_music_create_temporary",
        "b_playlist_create",
        "b_video_screen",
        "i_client_max_channels",
        "b_client_query_create",
    ];
    for m in modes {
        let Some(json) = load_caps_json(m) else {
            continue;
        };
        let recs = records_of(&json);
        for perm in EXCLUSIVE {
            let writable = recs
                .iter()
                .find(|r| {
                    r.family.contains("H.") && r.label == format!("servergroupaddperm {perm}")
                })
                .map(|r| r.verdict == "OK");
            let readable_note = recs
                .iter()
                .find(|r| r.family.contains("H.") && r.label == "lectura de los 5 exclusivos")
                .and_then(|r| r.notes.first())
                .map(|n| n.contains(&format!("{perm}=true")));
            let removable = recs
                .iter()
                .find(|r| {
                    r.family.contains("H.") && r.label == format!("servergroupdelperm {perm}")
                })
                .map(|r| r.verdict == "OK")
                // Si el borrado 1 a 1 no hizo falta (el LOTE funcionó), el
                // veredicto del LOTE cubre los 5.
                .or_else(|| {
                    recs.iter()
                        .find(|r| {
                            r.family.contains("H.")
                                && r.label == "servergroupdelperm LOTE (5 exclusivos)"
                        })
                        .map(|r| r.verdict == "OK")
                });
            let cell = |v: &Option<bool>| -> String {
                match v {
                    Some(true) => "OK".into(),
                    Some(false) => "ERROR".into(),
                    None => "—".into(),
                }
            };
            let readable = match readable_note {
                Some(true) => "OK".to_string(),
                Some(false) => "AUSENTE".to_string(),
                None => "—".to_string(),
            };
            doc.push_str(&format!(
                "| {perm} | {} | {readable} | {} | {m} |\n",
                cell(&writable),
                cell(&removable)
            ));
        }
    }
    doc.push('\n');

    // Otras diferencias de comportamiento.
    doc.push_str("## Otras diferencias de comportamiento observadas\n\n");
    for m in modes {
        let Some(json) = load_caps_json(m) else {
            continue;
        };
        let flags = json.get("connect_burst_flags");
        let flag = |k: &str| {
            flags.and_then(|f| f.get(k)).and_then(|v| match v {
                J::Bool(b) => Some(*b),
                _ => None,
            })
        };
        let extras = flags
            .and_then(|f| f.get("channellist_extra_fields"))
            .and_then(|v| v.as_arr())
            .map(|a| {
                a.iter()
                    .filter_map(|i| i.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        doc.push_str(&format!(
            "### modo `{m}`\n\n- `client_type_exact` en notifycliententerview: **{}**\n",
            flag("client_type_exact")
                .map(|b| b.to_string())
                .unwrap_or_else(|| "?".into())
        ));
        doc.push_str(&format!(
            "- campos extra de TeaSpeak en `channellist`: {}\n",
            if extras.is_empty() {
                "ninguno".into()
            } else {
                extras.join(", ")
            }
        ));
        doc.push_str(&format!(
            "- respuesta `notifyclientinfo` a `clientinfo`: **{}**\n",
            flag("notifyclientinfo_response")
                .map(|b| b.to_string())
                .unwrap_or_else(|| "?".into())
        ));
        doc.push_str(&format!(
            "- `channellistentries` visto: **{}**\n\n",
            flag("channellistentries_seen")
                .map(|b| b.to_string())
                .unwrap_or_else(|| "?".into())
        ));
    }

    // Conclusión.
    doc.push_str("## Conclusión\n\n");
    if names_by_mode.len() == 2 {
        let (n1, n2) = (&names_by_mode[0].1, &names_by_mode[1].1);
        if n1.len() == n2.len() {
            doc.push_str(&format!(
                "El catálogo de permisos es **idéntico en ambos modos** ({} permisos): el \
                 modo de cliente NO cambia lo que `permissionlist` devuelve. Las diferencias \
                 son de FORMATO de notificaciones (ver arriba), no de capacidades.\n",
                n1.len()
            ));
        } else {
            doc.push_str(&format!(
                "El catálogo DIFIERE: {} vs {} permisos (ver las listas arriba).\n",
                n1.len(),
                n2.len()
            ));
        }
    } else {
        doc.push_str("Falta la captura del segundo modo para cerrar la conclusión.\n");
    }
    // La sección «## Servidor real» la APPENDIXA la tarea 0.4R (no se
    // regenera desde caps_*.json): se conserva tal cual al regenerar el
    // resto del doc.
    if let Some(existing) = read_file(&format!("{DOCS_DIR}/mode-comparison.md"))
        && let Some(pos) = existing.find("\n## Servidor real")
    {
        doc.push_str(&existing[pos..]);
    }
    write_file(&format!("{DOCS_DIR}/mode-comparison.md"), &doc)?;
    eprintln!("[caps] escrito {DOCS_DIR}/mode-comparison.md");
    Ok(())
}
