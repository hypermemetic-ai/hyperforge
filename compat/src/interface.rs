//! Describe the named arguments Axon uses, from the same generated schemas
//! Synapse reads. Event objects retain their original tagged JSON shape.

use anyhow::{bail, ensure, Context, Result};
use plexus_core::plexus::{MethodRole, MethodSchema, PluginSchema};
use plexus_ir::{Child, Field, Held, Ir, Method, Returns, Shape, Ty, TypeDef};
use serde_json::Value;

// These three v5 parameter names are reserved in generated TypeScript
// clients. Keep Synapse's names on the implementation side of the boundary.
const FLAGS: [(&str, &str); 3] = [
    ("import", "import-repos"),
    ("private", "is-private"),
    ("protected", "is-protected"),
];

fn flag(key: &str, hyperforge: bool) -> String {
    if !hyperforge {
        return key.replace('_', "-");
    }
    FLAGS
        .iter()
        .find(|(source, _)| *source == key)
        .map_or_else(|| key.replace('_', "-"), |(_, name)| (*name).to_owned())
}

pub(super) fn key(flag: &str, hyperforge: bool) -> String {
    if !hyperforge {
        return flag.replace('-', "_");
    }
    FLAGS.iter().find(|(_, name)| *name == flag).map_or_else(
        || flag.replace('-', "_"),
        |(source, _)| (*source).to_owned(),
    )
}

pub(super) fn describe(schema: &PluginSchema, hyperforge: bool) -> Result<Ir> {
    let mut ir = Ir {
        activation: schema.namespace.clone(),
        doc: schema.description.clone(),
        context: None,
        methods: Vec::new(),
        children: Vec::new(),
        roles: Vec::new(),
        types: Vec::new(),
    };
    for method in &schema.methods {
        match method.role {
            MethodRole::Rpc => {
                let op = operation(method, &mut ir.types, hyperforge)
                    .with_context(|| format!("method {}", method.name))?;
                ir.methods.push(op);
            }
            MethodRole::StaticChild | MethodRole::DynamicChild { .. } => {
                let mut child = Child {
                    name: method.name.clone(),
                    doc: method.description.clone(),
                    activation: method.name.clone(),
                    held: Held::Fixed,
                    keys: Vec::new(),
                    list: None,
                    search: None,
                    fails: None,
                };
                if matches!(method.role, MethodRole::DynamicChild { .. }) {
                    ensure!(method.name == "pipeline", "unknown child {}", method.name);
                    child.fails = Some(Ty::Prim("json"));
                    child.keys.push(Field {
                        name: "name".to_owned(),
                        ty: Some(Ty::Prim("string")),
                        doc: "Registered pipeline name from ci pipelines".to_owned(),
                        ..Field::default()
                    });
                }
                ir.children.push(child);
            }
            _ => bail!("unsupported method role for {}", method.name),
        }
    }
    // Reject unresolved type names, bad key declarations and inconsistent
    // metadata at startup, before any client caches this interface.
    Ir::read(&ir.json_line())?;
    Ok(ir)
}

fn operation(method: &MethodSchema, types: &mut Vec<TypeDef>, hyperforge: bool) -> Result<Method> {
    ensure!(
        !method.bidirectional && method.input.is_none(),
        "requires caller input"
    );
    let mut params = Vec::new();
    if let Some(schema) = &method.params {
        let object = schema.as_value();
        let properties = object["properties"]
            .as_object()
            .context("expected named parameters")?;
        let required = object["required"].as_array();
        for (name, prop) in properties {
            let mut ty = parameter(name, prop, object, types, hyperforge)?;
            if !required.is_some_and(|names| names.iter().any(|v| v == name)) {
                ty = Ty::Option(Box::new(ty));
            }
            params.push(Field {
                name: flag(name, hyperforge),
                doc: doc(prop),
                ty: Some(ty),
                ..Field::default()
            });
        }
    }
    Ok(Method {
        name: method.name.clone(),
        doc: method.description.clone(),
        params,
        // All Hyperforge handlers yield event streams, including those
        // presented as a single collected result by v5's client generator.
        returns: Returns::Stream(Ty::Prim("json")),
        fails: Some(Ty::Prim("json")),
        input: None,
        progress: None,
        caller: None,
        grant: None,
        target: None,
        waits: true,
        companion: None,
    })
}

fn doc(value: &Value) -> String {
    value["description"].as_str().unwrap_or_default().to_owned()
}

fn parameter(
    name: &str,
    prop: &Value,
    root: &Value,
    types: &mut Vec<TypeDef>,
    hyperforge: bool,
) -> Result<Ty> {
    if let Some(reference) = prop["anyOf"][0]["$ref"]
        .as_str()
        .or_else(|| prop["$ref"].as_str())
    {
        let id = reference
            .strip_prefix("#/$defs/")
            .context("expected local type")?;
        if !types.iter().any(|def| def.name == id) {
            let def = &root["$defs"][id];
            if def["type"] == "string" && def["enum"].is_null() {
                return Ok(Ty::Prim("string"));
            }
            let values = def["enum"].as_array().context("expected enum")?;
            let cases = values
                .iter()
                .map(|value| {
                    let wire = value.as_str().context("expected a string enum case")?;
                    let name = wire.replace('_', "-");
                    Ok(Field {
                        wire: (wire != name).then(|| wire.to_owned()),
                        name,
                        ..Field::default()
                    })
                })
                .collect::<Result<_>>()?;
            types.push(TypeDef {
                name: id.to_owned(),
                doc: doc(def),
                shape: Shape::Enum(cases),
            });
        }
        return Ok(Ty::Named(id.to_owned()));
    }
    let ty = &prop["type"];
    // Some v5 flags used Value to accept string booleans. Require native
    // booleans for those switches, irrespective of JSON Schema union order.
    if !hyperforge && (ty.is_null() || ty.as_array().is_some_and(|v| v.len() > 2)) {
        return Ok(Ty::Prim("json"));
    }
    if ty.as_array().is_some_and(|kinds| kinds.len() > 2) {
        return Ok(match name {
            "forges" => Ty::List(Box::new(Ty::Prim("string"))),
            "create_remote" | "dry_run" | "delete_remote" | "heal" | "protected" | "force"
            | "execute" | "archived" | "persist_to_org" | "init" | "archive_source" | "mirror"
            | "private" | "retire" | "include_dismissed" | "create" | "allow_empty"
            | "only_dirty" | "clone" | "update" => Ty::Prim("bool"),
            _ => Ty::Prim("json"),
        });
    }
    let kind = ty
        .as_str()
        .or_else(|| ty.as_array()?.iter().find(|v| *v != "null")?.as_str());
    Ok(match kind {
        Some("string") => Ty::Prim("string"),
        Some("boolean") => Ty::Prim("bool"),
        Some("integer") if prop["format"] == "uint32" => Ty::Prim("u32"),
        Some("integer") if prop["format"] == "uint64" => Ty::Prim("u64"),
        Some("array") if prop["items"]["type"] == "string" => {
            Ty::List(Box::new(Ty::Prim("string")))
        }
        _ => bail!("unsupported parameter type for {name}"),
    })
}
