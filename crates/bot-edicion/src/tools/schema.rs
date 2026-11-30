//! Aplanado de los `inputSchema` que publica el servidor MCP (T1).
//!
//! rmcp genera los esquemas con schemars (draft 2020-12): `$defs` + `$ref`,
//! `"type": [T, "null"]` y `oneOf`/`anyOf` de constantes. MUCHOS clientes
//! MCP no resuelven los `$ref` y aplastan el esquema entero a `{}`: la IA
//! deja de saber qué argumentos acepta cada tool. Por eso el router
//! ([`super::tool_router`]) publica esquemas PLANOS generados aquí:
//!
//! * cada `"$ref": "#/$defs/Nombre"` se INLINEA (recursivamente), con las
//!   claves del sitio (description, format, …) mergeadas SOBRE la
//!   definición; si ambos lados traen `description` se concatenan como
//!   `"sitio — definición"`;
//! * protección de ciclos: pila de definiciones en resolución; si un `$ref`
//!   vuelve a una definición ya en la pila se sustituye por un objeto vacío
//!   conservando la `description` disponible (nunca se cuelga); lo mismo
//!   con un `$ref` NO resoluble: el nodo conserva todas sus otras claves;
//! * `"type": [T, "null"]` → `"type": T` (si quedara más de un no-null se
//!   conserva tal cual: el lint del router lo detecta);
//! * `oneOf`/`anyOf` cuyas ramas son TODAS constantes STRING (`{"const": v}`
//!   o `{"type":"string","enum":[v]}` de un solo valor, con `v` texto) se
//!   colapsan a un único `{"type":"string","enum":[…], "description": unión}`;
//!   si alguna constante NO es string, el combo se conserva tal cual;
//! * `oneOf`/`anyOf` donde todas las ramas menos una son EXACTAMENTE
//!   `{"type":"null"}` se sustituyen por la rama restante (aplanada); un
//!   `{}` vacío es wildcard y NO cuenta como rama nula;
//! * se eliminan `$defs`, `$schema` y `$id` donde aparezcan.
//!
//! Función PURA: la entrada no se muta (el aplanado trabaja sobre un clon).

use std::collections::BTreeMap;

use rmcp::model::JsonObject;
use serde_json::Value;

/// Definiciones de `$defs` de la raíz: nombre → cuerpo de la definición.
type Defs = BTreeMap<String, JsonObject>;

/// Aplana un `inputSchema` de rmcp para publicarlo sin `$ref` ni `$defs`.
///
/// Ver la doc del módulo para las reglas exactas. La entrada NO se muta.
#[must_use]
pub fn flatten_input_schema(schema: &JsonObject) -> JsonObject {
    let defs = collect_defs(schema);
    let mut root = Value::Object(schema.clone());
    flatten_value(&mut root, &defs, &mut Vec::new());
    // La entrada es un objeto y `flatten_object` sólo sustituye objetos por
    // objetos, así que el resultado también lo es.
    match root {
        Value::Object(map) => map,
        _ => JsonObject::new(),
    }
}

// ---------------------------------------------------------------------------
// Núcleo recursivo
// ---------------------------------------------------------------------------

/// Recorre un nodo del esquema: objetos vía [`flatten_object`], arrays
/// elemento a elemento (ramas de `oneOf`, `prefixItems`, …), escalares tal cual.
fn flatten_value(value: &mut Value, defs: &Defs, stack: &mut Vec<String>) {
    match value {
        Value::Object(obj) => flatten_object(obj, defs, stack),
        Value::Array(items) => {
            for item in items {
                flatten_value(item, defs, stack);
            }
        }
        _ => {}
    }
}

/// Aplana un objeto-esquema: `$ref` primero, colapsos de `oneOf`/`anyOf`
/// después, normalización de `type` array y recursión sobre el resto.
fn flatten_object(obj: &mut JsonObject, defs: &Defs, stack: &mut Vec<String>) {
    // Sólo aparecen en la raíz, pero se limpian donde aparezcan.
    obj.remove("$defs");
    obj.remove("$schema");
    obj.remove("$id");

    // 1. `$ref`: inlinear la definición y aplanarla; el resto del objeto
    //    (las claves del sitio) ya está dentro tras el merge.
    if let Some(reference) = obj.remove("$ref") {
        let reference = reference.as_str().unwrap_or_default().to_owned();
        resolve_ref(obj, &reference, defs, stack);
        return;
    }

    // 2. `oneOf`/`anyOf`: colapsos a forma plana.
    flatten_combos(obj, defs, stack);

    // 3. `"type": [T, "null"]` → `"type": T`.
    normalize_type_array(obj);

    // 4. Recursión sobre el resto (properties, items, prefixItems, not…).
    for (_, value) in obj.iter_mut() {
        flatten_value(value, defs, stack);
    }
}

/// Resuelve el `$ref` que había en `site` (ya retirado por el llamador):
/// base = definición (o vacío si hay ciclo) y merge de las claves del sitio
/// SOBRE ella; después se aplana la definición inlineada.
fn resolve_ref(site: &mut JsonObject, reference: &str, defs: &Defs, stack: &mut Vec<String>) {
    let name = reference.rsplit('/').next().unwrap_or(reference);
    let definition = defs.get(name);
    let en_ciclo = stack.iter().any(|en_pila| en_pila == name);

    // Base: la definición. En los dos casos "vacíos" (ciclo, o `$ref` no
    // resoluble por una definición ausente) la base es un objeto vacío con
    // la `description` disponible: el merge de abajo conserva el RESTO de
    // las claves del sitio, así que el nodo queda sólo SIN la `$ref`, sin
    // perder información (0.2.1).
    let mut merged = match (definition, en_ciclo) {
        (Some(def), false) => def.clone(),
        _ => {
            let mut vacio = JsonObject::new();
            if !site.contains_key("description")
                && let Some(descripcion) = definition.and_then(|d| d.get("description"))
            {
                vacio.insert("description".to_owned(), descripcion.clone());
            }
            vacio
        }
    };
    merge_site_over(site, &mut merged);
    *site = merged;

    // En ciclo la base no contiene `$ref` (está vacía): la pila es sólo
    // bookkeeping, empujarla aquí es inofensivo y simétrico.
    stack.push(name.to_owned());
    flatten_object(site, defs, stack);
    stack.pop();
}

/// Merge de las claves del `sitio` SOBRE la `base`. Excepción: si ambos
/// lados traen `description`, se concatenan como `"sitio — definición"`.
fn merge_site_over(site: &JsonObject, base: &mut JsonObject) {
    for (clave, valor) in site {
        if clave == "description"
            && let (Some(Value::String(base_desc)), Value::String(sitio_desc)) =
                (base.get("description"), valor)
        {
            let combinada = format!("{sitio_desc} — {base_desc}");
            base.insert("description".to_owned(), Value::String(combinada));
            continue;
        }
        base.insert(clave.clone(), valor.clone());
    }
}

/// Colapsos planos para `oneOf`/`anyOf` (las ramas se aplanan primero, que
/// pueden traer `$ref` o `type` array):
///
/// (a) todas constantes STRING → un único `{"type":"string","enum":[…], …}`;
/// (b) todas menos una EXACTAMENTE `{"type":"null"}` → la rama restante,
///     con las claves del sitio mergeadas encima.
fn flatten_combos(obj: &mut JsonObject, defs: &Defs, stack: &mut Vec<String>) {
    for combo in ["oneOf", "anyOf"] {
        if let Some(Value::Array(ramas)) = obj.get_mut(combo) {
            for rama in ramas.iter_mut() {
                flatten_value(rama, defs, stack);
            }
        }
        // Copia para analizar sin retener el préstamo mutable de `obj`.
        let Some(Value::Array(ramas)) = obj.get(combo) else {
            continue;
        };
        let ramas: Vec<Value> = ramas.clone();
        if ramas.is_empty() {
            continue;
        }

        // (a) colapso de constantes a `enum`.
        if ramas.iter().all(|rama| const_enum_value(rama).is_some()) {
            let descripcion_sitio = obj
                .get("description")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let colapsado = collapse_const_enum(&ramas, descripcion_sitio.as_deref());
            obj.remove(combo);
            for (clave, valor) in colapsado {
                obj.insert(clave, valor);
            }
            return;
        }

        // (b) todas menos una, nulas o vacías → la rama restante.
        let no_nulas: Vec<&Value> = ramas.iter().filter(|rama| !is_null_branch(rama)).collect();
        if no_nulas.len() == 1 && ramas.len() > 1 {
            let mut merged = no_nulas[0].as_object().cloned().unwrap_or_default();
            let mut sitio = obj.clone();
            sitio.remove(combo);
            merge_site_over(&sitio, &mut merged);
            *obj = merged;
            // La rama ya venía aplanada; re-atravesar es idempotente y cubre
            // las claves del sitio recién mergeadas.
            flatten_object(obj, defs, stack);
            return;
        }
    }
}

/// `"type": [T, "null"]` → `"type": T`. Si el array tiene MÁS de un valor
/// no-null (o queda vacío) se conserva tal cual: el lint del router lo
/// detectará.
fn normalize_type_array(obj: &mut JsonObject) {
    let unico = {
        let Some(Value::Array(types)) = obj.get("type") else {
            return;
        };
        let no_nulos: Vec<Value> = types
            .iter()
            .filter(|tipo| tipo.as_str() != Some("null"))
            .cloned()
            .collect();
        if no_nulos.len() == 1 {
            no_nulos.into_iter().next()
        } else {
            None
        }
    };
    if let Some(tipo) = unico {
        obj.insert("type".to_owned(), tipo);
    }
}

// ---------------------------------------------------------------------------
// Helpers de colapso
// ---------------------------------------------------------------------------

/// El valor de una rama colapsable a constante de enum: `{"const": v, …}` o
/// `{"type":"string","enum":[v], …}` con UN solo valor — SIEMPRE con `v`
/// STRING; `None` en otro caso (0.2.1: una constante no string NO colapsa
/// el combo, que se devuelve tal cual para que el lint del router lo cace
/// si procede, en vez de inventar un `enum` mixto con `"type":"string"`
/// mentiroso).
fn const_enum_value(rama: &Value) -> Option<&str> {
    let obj = rama.as_object()?;
    if let Some(constante) = obj.get("const") {
        return constante.as_str();
    }
    if obj.get("type").and_then(Value::as_str) == Some("string")
        && let Some(valores) = obj.get("enum").and_then(Value::as_array)
        && valores.len() == 1
    {
        return valores[0].as_str();
    }
    None
}

/// ¿Rama "ausente"? EXACTAMENTE `{"type":"null"}` (0.2.1: un objeto vacío
/// `{}` en JSON Schema es wildcard — matchea cualquier valor — y NO se
/// trata como rama nula).
fn is_null_branch(rama: &Value) -> bool {
    rama.as_object().is_some_and(|obj| {
        obj.len() == 1 && obj.get("type").and_then(Value::as_str) == Some("null")
    })
}

/// Colapsa ramas de constantes (ya validadas con [`const_enum_value`]) a un
/// único `{"type":"string","enum":[…], "description": unión}`. La unión
/// empieza por la `description` del propio nodo (si la hay) y sigue con la
/// de cada rama, separadas por salto de línea.
fn collapse_const_enum(ramas: &[Value], descripcion_sitio: Option<&str>) -> JsonObject {
    let mut colapsado = JsonObject::new();
    colapsado.insert("type".to_owned(), Value::String("string".to_owned()));

    let mut descripciones: Vec<String> = Vec::new();
    if let Some(descripcion) = descripcion_sitio.filter(|d| !d.trim().is_empty()) {
        descripciones.push(descripcion.to_owned());
    }

    let mut valores = Vec::with_capacity(ramas.len());
    for rama in ramas {
        valores.push(Value::String(
            const_enum_value(rama)
                .expect("ramas ya validadas con const_enum_value")
                .to_owned(),
        ));
        if let Some(descripcion) = rama.get("description").and_then(Value::as_str)
            && !descripcion.trim().is_empty()
        {
            descripciones.push(descripcion.to_owned());
        }
    }
    colapsado.insert("enum".to_owned(), Value::Array(valores));
    if !descripciones.is_empty() {
        colapsado.insert(
            "description".to_owned(),
            Value::String(descripciones.join("\n")),
        );
    }
    colapsado
}

/// `$defs` de la raíz del esquema (vacío si no hay).
fn collect_defs(schema: &JsonObject) -> Defs {
    schema
        .get("$defs")
        .and_then(Value::as_object)
        .map(|defs| {
            defs.iter()
                .filter_map(|(nombre, def)| {
                    def.as_object().map(|obj| (nombre.clone(), obj.clone()))
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `json!(…)` como objeto-esquema (panics si el literal no es objeto).
    fn obj(value: Value) -> JsonObject {
        value
            .as_object()
            .expect("el literal debe ser un objeto")
            .clone()
    }

    /// Esquema de una tool del router real (por nombre exacto).
    fn schema_de(
        router: &rmcp::handler::server::router::tool::ToolRouter<crate::server::BotServer>,
        name: &str,
    ) -> JsonObject {
        router
            .map
            .get(name)
            .unwrap_or_else(|| panic!("la tool `{name}` debe existir en el router"))
            .attr
            .input_schema
            .as_ref()
            .clone()
    }

    /// Visita TODO nodo-objeto del árbol del esquema.
    fn walk_schema(value: &Value, visit: &mut dyn FnMut(&JsonObject)) {
        match value {
            Value::Object(map) => {
                visit(map);
                for hijo in map.values() {
                    walk_schema(hijo, visit);
                }
            }
            Value::Array(items) => {
                for item in items {
                    walk_schema(item, visit);
                }
            }
            _ => {}
        }
    }

    // -- (a) unitarios con esquemas literales --------------------------------

    #[test]
    fn resuelve_ref_y_concatena_descriptions() {
        let entrada = obj(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "Modo": {
                    "description": "definición del modo",
                    "oneOf": [
                        {"const": "rapido", "type": "string", "description": "rápido"},
                        {"const": "lento", "type": "string", "description": "lento"}
                    ]
                }
            },
            "type": "object",
            "properties": {
                "modo": {"$ref": "#/$defs/Modo", "description": "del sitio"}
            }
        }));
        let plano = flatten_input_schema(&entrada);

        // Sin claves raíz prohibidas.
        assert!(plano.get("$defs").is_none());
        assert!(plano.get("$schema").is_none());
        assert!(plano.get("$id").is_none());

        // La propiedad quedó como enum plano, con las descriptions unidas
        // (sitio primero, luego definición y ramas).
        let modo = &plano["properties"]["modo"];
        assert_eq!(modo["type"], json!("string"));
        assert_eq!(modo["enum"], json!(["rapido", "lento"]));
        let descripcion = modo["description"].as_str().expect("description");
        assert!(
            descripcion.starts_with("del sitio"),
            "sitio primero: {descripcion}"
        );
        assert!(
            descripcion.contains("definición del modo"),
            "incluye la def: {descripcion}"
        );
        assert!(
            descripcion.contains("rápido") && descripcion.contains("lento"),
            "unión de ramas: {descripcion}"
        );
    }

    #[test]
    fn type_array_con_null_se_reduce_y_multi_se_conserva() {
        let entrada = obj(json!({
            "type": "object",
            "properties": {
                "a": {"description": "texto opcional", "type": ["string", "null"]},
                "b": {"description": "multi", "type": ["integer", "string", "null"]}
            }
        }));
        let plano = flatten_input_schema(&entrada);
        assert_eq!(plano["properties"]["a"]["type"], json!("string"));
        // Más de un no-null: tal cual (el lint lo detectará).
        assert_eq!(
            plano["properties"]["b"]["type"],
            json!(["integer", "string", "null"])
        );
    }

    #[test]
    fn any_con_rama_null_se_colapsa_a_la_restante() {
        let entrada = obj(json!({
            "type": "object",
            "properties": {
                "kind": {
                    "anyOf": [
                        {"type": "string", "enum": ["bool", "int"], "description": "definición"},
                        {"type": "null"}
                    ],
                    "description": "del sitio",
                    "default": null
                }
            }
        }));
        let plano = flatten_input_schema(&entrada);
        let kind = &plano["properties"]["kind"];
        assert!(
            kind.get("anyOf").is_none(),
            "la rama null desaparece: {kind}"
        );
        assert_eq!(kind["type"], json!("string"));
        assert_eq!(kind["enum"], json!(["bool", "int"]));
        assert_eq!(
            kind["description"],
            json!("del sitio — definición"),
            "sitio — definición"
        );
        assert_eq!(kind["default"], json!(null));
    }

    /// `{}` en JSON Schema es wildcard (matchea cualquier valor): NO se
    /// trata como rama nula y el `oneOf` se conserva tal cual (0.2.1). Sólo
    /// `{"type":"null"}` exacto colapsa (ver
    /// [`any_con_rama_null_se_colapsa_a_la_restante`]).
    #[test]
    fn objeto_vacio_en_oneof_no_es_rama_nula() {
        let entrada = obj(json!({
            "type": "object",
            "properties": {
                "x": {
                    "oneOf": [
                        {},
                        {"description": "rama real", "type": "string"}
                    ]
                }
            }
        }));
        let plano = flatten_input_schema(&entrada);
        let x = &plano["properties"]["x"];
        let one_of = x["oneOf"].as_array().expect("el oneOf se conserva");
        assert_eq!(one_of.len(), 2, "el wildcard no colapsa: {x}");
        // La rama real sigue aplanada dentro del oneOf.
        assert_eq!(one_of[1]["type"], json!("string"));
        assert_eq!(one_of[1]["description"], json!("rama real"));
    }

    /// Una rama con constante NO string (`{"const": 1}`) impide el colapso:
    /// el `oneOf` se devuelve tal cual (el lint del router lo caza si
    /// procede) en vez de inventar un `enum` mixto con `"type":"string"`
    /// mentiroso (0.2.1).
    #[test]
    fn const_no_string_no_colapsa_el_oneof() {
        let entrada = obj(json!({
            "type": "object",
            "properties": {
                "x": {"oneOf": [{"const": 1}, {"const": "a"}]}
            }
        }));
        let plano = flatten_input_schema(&entrada);
        let x = &plano["properties"]["x"];
        assert!(x.get("enum").is_none(), "no se inventa enum mixto: {x}");
        let one_of = x["oneOf"].as_array().expect("el oneOf se conserva");
        assert_eq!(one_of.len(), 2, "{x}");
    }

    /// `$ref` NO resoluble (la definición no está en `$defs`): el nodo del
    /// sitio se conserva COMPLETO salvo la clave `$ref` (0.2.1: no perder
    /// `description` ni el resto de claves). Con schemars 1.2.3 es
    /// inalcanzable, pero es el contrato si algún día aparece.
    #[test]
    fn ref_no_resoluble_conserva_las_claves_del_sitio() {
        let entrada = obj(json!({
            "$defs": {"Otra": {"type": "string"}},
            "type": "object",
            "properties": {
                "x": {
                    "$ref": "#/$defs/NoExiste",
                    "description": "del sitio",
                    "default": 5
                }
            }
        }));
        let plano = flatten_input_schema(&entrada);
        let x = &plano["properties"]["x"];
        assert!(x.get("$ref").is_none(), "la $ref desaparece: {x}");
        assert_eq!(x["description"], json!("del sitio"));
        assert_eq!(x["default"], json!(5));
    }

    #[test]
    fn los_ciclos_no_se_cuelgan() {
        let entrada = obj(json!({
            "$defs": {
                "Nodo": {
                    "description": "nodo recursivo",
                    "type": "object",
                    "properties": {
                        "hijo": {"$ref": "#/$defs/Nodo"},
                        "nombre": {"description": "nombre", "type": "string"}
                    }
                }
            },
            "type": "object",
            "properties": {"raiz": {"$ref": "#/$defs/Nodo", "description": "raíz"}}
        }));
        // Si el guard de ciclos fallara, este test no terminaría.
        let plano = flatten_input_schema(&entrada);
        let raiz = &plano["properties"]["raiz"];
        assert_eq!(raiz["type"], json!("object"));
        assert_eq!(raiz["description"], json!("raíz — nodo recursivo"));
        // El `$ref` cíclico se sustituye por un objeto vacío conservando la
        // description disponible (la de la definición).
        let hijo = &raiz["properties"]["hijo"];
        assert!(hijo.get("$ref").is_none());
        assert_eq!(hijo["description"], json!("nodo recursivo"));
        // El hermano no cíclico se mantiene intacto.
        assert_eq!(raiz["properties"]["nombre"]["type"], json!("string"));
    }

    // -- (b) LINT sobre el router REAL ---------------------------------------
    //
    // GENÉRICO a propósito: las reglas valen para TODAS las tools (nada de
    // `$ref`/`$defs`, sin `type` array, `oneOf` sólo en probe_run,
    // descripciones presentes). La FORMA EXACTA de las tools de permisos
    // (perm_set/perm_remove/perm_list: target_type plano, `target` legado
    // oculto, `required`…) se congela en la sección (d); estos asserts no
    // la repiten.

    #[test]
    fn lint_esquemas_del_router_real() {
        let router = crate::tools::tool_router();
        assert_eq!(
            router.map.len(),
            41, // 40 + perm_set_multi (Fase 5 §C): actualiza este lint si cambia
            "el nº de tools cambió: actualiza este lint"
        );

        for (name, route) in &router.map {
            let schema = route.attr.input_schema.as_ref();
            let serializado = serde_json::to_string(schema).expect("schema serializable");
            for prohibida in ["$ref", "$defs", "$schema"] {
                assert!(
                    !serializado.contains(prohibida),
                    "tool `{name}`: contiene `{prohibida}`:\n{serializado}"
                );
            }

            walk_schema(&Value::Object(schema.clone()), &mut |nodo| {
                // Ningún `type` puede ser array tras el aplanado.
                if let Some(tipo) = nodo.get("type") {
                    assert!(!tipo.is_array(), "tool `{name}`: `type` es array: {tipo}");
                }
                // `oneOf`/`anyOf` sólo dentro de probe_run (las acciones de
                // escenario); en cualquier otra tool es un fallo con nombre.
                for combo in ["oneOf", "anyOf"] {
                    if nodo.contains_key(combo) {
                        assert_eq!(
                            name.as_ref(),
                            "probe_run",
                            "tool `{name}`: `{combo}` sólo está permitido en probe_run"
                        );
                    }
                }
                // Cada propiedad: description no vacía Y (type | enum |
                // oneOf | anyOf) para que la IA sepa qué acepta.
                if let Some(Value::Object(props)) = nodo.get("properties") {
                    for (prop, esquema) in props {
                        let e = esquema.as_object().expect("propiedad objeto");
                        // Las claves PascalCase son el TAG de una variante de
                        // enum externamente etiquetado de serde (p. ej. las
                        // acciones de `probe_run`: `JoinChannel`, `MoveTo`,
                        // `AddToServerGroup`, `RemoveFromServerGroup`,
                        // `SetChannelGroup`, `SetClientPermission`,
                        // `SetGroupPermission`, …): no son un argumento de
                        // la IA y no llevan description propia (la trae la
                        // rama). Se saltan.
                        if prop.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                            continue;
                        }
                        let descripcion =
                            e.get("description").and_then(Value::as_str).unwrap_or("");
                        assert!(
                            !descripcion.trim().is_empty(),
                            "tool `{name}`: propiedad `{prop}` sin description"
                        );
                        assert!(
                            e.contains_key("type")
                                || e.contains_key("enum")
                                || e.contains_key("oneOf")
                                || e.contains_key("anyOf"),
                            "tool `{name}`: propiedad `{prop}` sin type/enum/oneOf/anyOf: {e:?}"
                        );
                    }
                }
            });
        }
    }

    // -- (c) forma exacta de tools ESTABLES ----------------------------------
    // (tools que la otra tarea en paralelo no toca).

    #[test]
    fn group_list_kind_es_enum_plano() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "group_list");
        let kind = &schema["properties"]["kind"];
        assert_eq!(kind["type"], json!("string"));
        assert_eq!(kind["enum"], json!(["server", "channel"]));
        let descripcion = kind["description"].as_str().expect("description");
        assert!(!descripcion.trim().is_empty(), "description: {descripcion}");
    }

    #[test]
    fn channel_create_tipos_escalares() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "channel_create");
        // `type: [boolean, "null"]` → "boolean" plano.
        assert_eq!(schema["properties"]["permanent"]["type"], json!("boolean"));
        // `type: [integer, "null"]` → "integer" plano.
        assert_eq!(
            schema["properties"]["max_clients"]["type"],
            json!("integer")
        );
    }

    #[test]
    fn probe_run_cases_conserva_el_oneof_de_acciones() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "probe_run");
        // cases.items = ScenarioCaseArg; las ACCIONES viven en
        // cases.items.properties.actions.items = ScenarioActionArg (el
        // oneOf externamente etiquetado de ScenarioAction).
        let acciones = &schema["properties"]["cases"]["items"]["properties"]["actions"]["items"];
        let descripcion = acciones["description"]
            .as_str()
            .expect("description de items");
        assert!(!descripcion.trim().is_empty());
        let one_of = acciones["oneOf"].as_array().expect("oneOf de acciones");
        assert!(!one_of.is_empty(), "las acciones deben seguir en un oneOf");
        for rama in one_of {
            let rama_desc = rama
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            assert!(!rama_desc.trim().is_empty(), "rama sin description: {rama}");
        }
    }

    #[test]
    fn server_connect_forma_plana_publicada() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "server_connect");
        // Sólo `host` es requerido (todo lo demás tiene default).
        assert_eq!(schema["required"], json!(["host"]));
        let props = schema["properties"].as_object().expect("properties");
        for campo in [
            "host",
            "port",
            "privilege_key",
            "name",
            "nickname_prefix",
            "client_mode",
        ] {
            assert!(
                props.contains_key(campo),
                "server_connect publica `{campo}`: {props:?}"
            );
        }
        assert_eq!(props["host"]["type"], json!("string"));
        // `port: Option<u16>` → integer plano tras el aplanado.
        assert_eq!(props["port"]["type"], json!("integer"));
        assert_eq!(props["privilege_key"]["type"], json!("string"));
        assert_eq!(props["name"]["type"], json!("string"));
        assert_eq!(props["nickname_prefix"]["type"], json!("string"));
        // client_mode: enum PLANO (auto|teaspeak|ts3), igual que los demás
        // enums planos del repo (GroupKindArg/target_type).
        let mode = &props["client_mode"];
        assert_eq!(mode["type"], json!("string"));
        assert_eq!(mode["enum"], json!(["auto", "teaspeak", "ts3"]));
        assert!(
            !mode["description"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
            "client_mode sin description: {mode}"
        );
    }

    #[test]
    fn server_disconnect_sin_argumentos() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "server_disconnect");
        // Sin args: schema tipo objeto (igual que connection_status).
        assert_eq!(schema["type"], json!("object"));
        let props = schema.get("properties").and_then(Value::as_object);
        assert!(
            props.is_none_or(|p| p.is_empty()),
            "server_disconnect no acepta argumentos: {schema:?}"
        );
        let required = schema.get("required").and_then(Value::as_array);
        assert!(
            required.is_none_or(Vec::is_empty),
            "nada requerido: {schema:?}"
        );
    }

    // -- (d) forma exacta de las tools de PERMISOS (0.2.1) -------------------
    //
    // La tarea del esquema plano (target_type + espejos de Args) ya
    // aterrizó: aquí se congela la forma EXACTA publicada de
    // perm_set/perm_remove/perm_list para que ni el aplanador ni los
    // espejos (`PermSetArgsSchema`/`PermRemoveArgsSchema`/`PermListArgsSchema`)
    // deriven sin que un test salte. El ANTI-DRIFT espejo↔Args (round-trip
    // y `required`) vive en changes.rs/read.rs; aquí sólo forma publicada.

    /// El bloque de destino PLANO común a las tres tools (0.2.1):
    /// `target_type` enum exacto, SIN el `target` legado, y
    /// `group`/`channel`/`client` publicados como string con description.
    fn assert_destino_plano(schema: &JsonObject) {
        let props = schema["properties"].as_object().expect("properties");
        assert!(
            !props.contains_key("target"),
            "el legado `target` NO se publica: {props:?}"
        );
        let target_type = &props["target_type"];
        assert_eq!(target_type["type"], json!("string"));
        assert_eq!(
            target_type["enum"],
            json!([
                "server_group",
                "channel_group",
                "channel",
                "client",
                "channel_client"
            ])
        );
        assert!(
            !target_type["description"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty(),
            "target_type sin description: {target_type}"
        );
        for campo in ["group", "channel", "client"] {
            let prop = &props[campo];
            assert_eq!(prop["type"], json!("string"), "campo `{campo}`");
            assert!(
                !prop["description"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .is_empty(),
                "campo `{campo}` sin description: {prop}"
            );
        }
    }

    #[test]
    fn perm_set_forma_exacta_publicada() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "perm_set");
        assert_destino_plano(&schema);
        assert_eq!(schema["required"], json!(["perms"]));
        let props = schema["properties"].as_object().expect("properties");
        let perms = &props["perms"];
        assert_eq!(perms["type"], json!("array"));
        let items = perms["items"].as_object().expect("items de perms");
        for campo in ["name", "value", "negated", "skip"] {
            assert!(
                items["properties"]
                    .as_object()
                    .is_some_and(|p| p.contains_key(campo)),
                "perms.items publica `{campo}`: {items:?}"
            );
        }
    }

    #[test]
    fn perm_remove_forma_exacta_publicada() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "perm_remove");
        assert_destino_plano(&schema);
        assert_eq!(schema["required"], json!(["names"]));
        let props = schema["properties"].as_object().expect("properties");
        let names = &props["names"];
        assert_eq!(names["type"], json!("array"));
        assert_eq!(names["items"]["type"], json!("string"));
        // dry_run (preview de la destructiva) publicado como boolean.
        assert_eq!(props["dry_run"]["type"], json!("boolean"));
    }

    #[test]
    fn perm_list_forma_exacta_publicada() {
        let router = crate::tools::tool_router();
        let schema = schema_de(&router, "perm_list");
        assert_destino_plano(&schema);
        // Todo opcional: sin `required` (o vacío si schemars lo emitiera).
        let required = schema
            .get("required")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert!(required.is_empty(), "perm_list no exige nada: {required:?}");
    }
}

/// Soporte COMPARTIDO de los tests anti-drift de las tools de permisos
/// (`tools/changes.rs` y `tools/read.rs`, 0.2.1). Vive aquí porque el
/// esquema que se contrasta es el PUBLICADO por el router real (ya
/// aplanado). Sólo compila con `cargo test`.
#[cfg(test)]
pub(crate) mod test_support {
    use rmcp::model::JsonObject;
    use serde_json::Value;

    /// Esquema PUBLICADO (ya aplanado) de una tool del router real, por
    /// nombre exacto.
    pub(crate) fn esquema_publicado(name: &str) -> JsonObject {
        crate::tools::tool_router()
            .map
            .get(name)
            .unwrap_or_else(|| panic!("la tool `{name}` debe existir en el router"))
            .attr
            .input_schema
            .as_ref()
            .clone()
    }

    /// Propiedades del esquema (panics si el esquema no declara ninguna).
    pub(crate) fn propiedades(schema: &JsonObject) -> JsonObject {
        schema
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_else(|| panic!("el esquema no declara properties: {schema:?}"))
    }

    /// Claves `required` del esquema (vacío si no las declara).
    pub(crate) fn requeridos(schema: &JsonObject) -> Vec<String> {
        schema
            .get("required")
            .and_then(Value::as_array)
            .map(|valores| {
                valores
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// POBLA un nodo de esquema con un valor del TIPO que declara: enum→su
    /// primer valor, string→"x", integer/number→1, boolean→true, array→un
    /// elemento poblado, objeto→sus properties poblados, resto→null.
    pub(crate) fn poblar(nodo: &Value) -> Value {
        let Some(obj) = nodo.as_object() else {
            return Value::Null;
        };
        // El enum ANTES que el type: el valor debe ser una variante válida
        // (p. ej. `target_type`), no un "x" genérico.
        if let Some(Value::Array(valores)) = obj.get("enum")
            && let Some(primero) = valores.first()
        {
            return primero.clone();
        }
        match obj.get("type").and_then(Value::as_str) {
            Some("string") => Value::String("x".to_owned()),
            Some("integer") | Some("number") => Value::from(1),
            Some("boolean") => Value::Bool(true),
            Some("array") => {
                Value::Array(vec![obj.get("items").map(poblar).unwrap_or(Value::Null)])
            }
            Some("object") => Value::Object(
                obj.get("properties")
                    .and_then(Value::as_object)
                    .map(|props| {
                        props
                            .iter()
                            .map(|(campo, esquema)| (campo.clone(), poblar(esquema)))
                            .collect()
                    })
                    .unwrap_or_default(),
            ),
            _ => Value::Null,
        }
    }

    /// El JSON de entrada poblado con TODAS las properties del esquema.
    pub(crate) fn poblado_de(schema: &JsonObject) -> Value {
        Value::Object(
            propiedades(schema)
                .iter()
                .map(|(campo, nodo)| (campo.clone(), poblar(nodo)))
                .collect(),
        )
    }

    /// Paso 2 del mecanismo anti-drift (0.2.1): para cada propiedad
    /// publicada, quitarla del JSON poblado falla SÓLO si el espejo la
    /// declara `required` — y una NO `required` no puede fallar (el
    /// `required` del espejo == lo que serde exige de verdad).
    pub(crate) fn drift_requiredness<T>(
        tool: &str,
        completo: &Value,
        propiedades: &JsonObject,
        requeridos: &[String],
    ) where
        T: serde::de::DeserializeOwned + std::fmt::Debug,
    {
        for campo in propiedades.keys() {
            let mut sin_campo = completo.clone();
            sin_campo.as_object_mut().expect("objeto").remove(campo);
            let sin_args = serde_json::from_value::<T>(sin_campo);
            if requeridos.iter().any(|r| r == campo) {
                assert!(
                    sin_args.is_err(),
                    "`{tool}`: el espejo declara `{campo}` requerido pero el Args lo \
                     acepta ausente (actualiza el espejo)"
                );
            } else {
                assert!(
                    sin_args.is_ok(),
                    "`{tool}`: el Args EXIGE `{campo}` pero el espejo NO lo declara \
                     requerido: {:?}",
                    sin_args.err()
                );
            }
        }
    }

    /// Paso 3 del mecanismo anti-drift (0.2.1): las claves del Args
    /// serializado POPULADO (su lista real de campos vía `Serialize`) deben
    /// estar publicadas o ser legado; toda property publicada debe seguir
    /// existiendo en el Args. Añadir/renombrar/borrar un campo de un lado
    /// sin tocar el otro ROMPE el test con el nombre del campo.
    pub(crate) fn drift_campos_publicados(tool: &str, args_poblado: &Value, legado: &[&str]) {
        let schema = esquema_publicado(tool);
        let props = propiedades(&schema);
        let claves = args_poblado
            .as_object()
            .expect("el Args serializa a objeto")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for clave in &claves {
            assert!(
                props.contains_key(clave) || legado.contains(&clave.as_str()),
                "`{tool}`: el Args tiene el campo `{clave}` y el esquema NO lo publica \
                 (¿añadiste/renombraste un campo sin tocar el espejo?)"
            );
        }
        for campo in props.keys() {
            assert!(
                claves.contains(campo),
                "`{tool}`: el esquema publica `{campo}` que el Args ya no tiene \
                 (¿renombraste/borraste un campo sin tocar el espejo?)"
            );
        }
    }
}
