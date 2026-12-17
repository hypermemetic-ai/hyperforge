//! Native Layers IR from the Rust parameter records and tagged event enums.
use anyhow::{bail, Context, Result};
use plexus_ir::{Field, Shape, Ty, TypeDef};
use serde_json::Value;

// These three v5 parameter names are reserved in generated TypeScript
// clients. Preserve the original Rust argument names inside the service.
const FLAGS: [(&str, &str); 3] = [
    ("import", "import-repos"),
    ("private", "is-private"),
    ("protected", "is-protected"),
];

fn flag(key: &str) -> String {
    FLAGS
        .iter()
        .find(|(source, _)| *source == key)
        .map_or_else(|| key.replace('_', "-"), |(_, name)| (*name).to_owned())
}

pub(super) fn key(flag: &str) -> String {
    FLAGS.iter().find(|(_, name)| *name == flag).map_or_else(
        || flag.replace('-', "_"),
        |(source, _)| (*source).to_owned(),
    )
}

pub(super) fn params<T: schemars::JsonSchema>(types: &mut Vec<TypeDef>) -> Result<Vec<Field>> {
    let schema = schemars::schema_for!(T);
    let object = schema.as_value();
    let mut params = Vec::new();
    if let Some(properties) = object["properties"].as_object() {
        let required = object["required"].as_array();
        for (name, prop) in properties {
            let mut ty = parameter(name, prop, object, types)?;
            if !required.is_some_and(|names| names.iter().any(|v| v == name)) {
                ty = Ty::Option(Box::new(ty));
            }
            params.push(Field {
                name: flag(name),
                doc: doc(prop),
                ty: Some(ty),
                ..Field::default()
            });
        }
    }
    Ok(params)
}

fn doc(value: &Value) -> String {
    value["description"].as_str().unwrap_or_default().to_owned()
}

fn parameter(name: &str, prop: &Value, root: &Value, types: &mut Vec<TypeDef>) -> Result<Ty> {
    if let Some(reference) = prop["anyOf"][0]["$ref"]
        .as_str()
        .or_else(|| prop["$ref"].as_str())
    {
        let id = reference
            .strip_prefix("#/$defs/")
            .context("expected local type")?;
        if !types.iter().any(|def| def.name == id) {
            let def = &root["$defs"][id];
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
    if ty.is_null() || ty.as_array().is_some_and(|kinds| kinds.len() > 2) {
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

// Existing consumers discriminate events by "type" on a flat record. Retain
// that wire contract. A field absent from any case is optional. Only fields
// whose schemas disagree, or have arbitrary JSON content, need a JSON type.
pub(super) fn events<E: schemars::JsonSchema>(types: &mut Vec<TypeDef>) -> Result<()> {
    use std::collections::BTreeMap;
    let schema = schemars::schema_for!(E);
    let root = schema.as_value();
    let variants = root["oneOf"]
        .as_array()
        .context("expected a tagged event enum")?;
    let mut tags = vec![];
    let mut fields = BTreeMap::new();
    for v in variants {
        let props = v["properties"].as_object().context("event fields")?;
        let tag = props["type"]["const"].as_str().context("event tag")?;
        tags.push(Field {
            name: tag.replace('_', "-"),
            wire: tag.contains('_').then(|| tag.to_owned()),
            doc: doc(v),
            ..Field::default()
        });
        for (key, spec) in props {
            if key == "type" {
                continue;
            }
            let ty = output(spec, root, types)?;
            let required = v["required"]
                .as_array()
                .is_some_and(|keys| keys.iter().any(|k| k == key));
            let (saved, count) = fields.entry(key.clone()).or_insert((ty.clone(), 0));
            if *saved != ty {
                *saved = Ty::Prim("json");
            }
            if required {
                *count += 1;
            }
        }
    }
    types.push(TypeDef {
        name: "event-kind".into(),
        doc: String::new(),
        shape: Shape::Enum(tags),
    });
    let mut record = vec![Field {
        name: "type".into(),
        ty: Some(Ty::Named("event-kind".into())),
        ..Field::default()
    }];
    for (name, (ty, count)) in fields {
        record.push(Field {
            name,
            ty: Some(if count == variants.len() || matches!(ty, Ty::Option(_)) {
                ty
            } else {
                Ty::Option(Box::new(ty))
            }),
            ..Field::default()
        });
    }
    types.push(TypeDef {
        name: "event".into(),
        doc: doc(root),
        shape: Shape::Record(record),
    });
    Ok(())
}

fn output(spec: &Value, root: &Value, types: &mut Vec<TypeDef>) -> Result<Ty> {
    if let Some(key) = spec["$ref"]
        .as_str()
        .and_then(|s| s.strip_prefix("#/$defs/"))
    {
        let def = &root["$defs"][key];
        if let Some(props) = def["properties"].as_object() {
            if !types.iter().any(|t| t.name == key) {
                let index = types.len();
                types.push(TypeDef {
                    name: key.into(),
                    doc: doc(def),
                    shape: Shape::Record(Vec::new()),
                });
                let mut fields = vec![];
                for (name, field) in props {
                    let mut ty = output(field, root, types)?;
                    if !matches!(ty, Ty::Option(_))
                        && !def["required"]
                            .as_array()
                            .is_some_and(|r| r.iter().any(|k| k == name))
                    {
                        ty = Ty::Option(Box::new(ty));
                    }
                    fields.push(Field {
                        name: name.clone(),
                        doc: doc(field),
                        ty: Some(ty),
                        ..Field::default()
                    });
                }
                types[index].shape = Shape::Record(fields);
            }
            return Ok(Ty::Named(key.into()));
        }
        if def["enum"].is_array() {
            return parameter(key, spec, root, types);
        }
        return Ok(Ty::Prim("json"));
    }
    if let Some(options) = spec["anyOf"].as_array() {
        if options.len() == 2 && options[1]["type"] == "null" {
            return Ok(Ty::Option(Box::new(output(&options[0], root, types)?)));
        }
    }
    let kind = &spec["type"];
    let ty =
        match kind.as_str().or_else(|| kind[0].as_str()) {
            Some("string") => Ty::Prim("string"),
            Some("boolean") => Ty::Prim("bool"),
            Some("integer") => Ty::Prim(match spec["format"].as_str() {
                Some("uint32") => "u32",
                Some("uint64" | "uint") => "u64",
                Some("int32") => "s32",
                Some("int64") => "s64",
                _ => "json",
            }),
            Some("array") => Ty::List(Box::new(output(&spec["items"], root, types)?)),
            Some("object") if spec["additionalProperties"].is_object() => Ty::Map(Box::new(
                output(&spec["additionalProperties"], root, types)?,
            )),
            _ => Ty::Prim("json"),
        };
    Ok(if kind.is_array() {
        Ty::Option(Box::new(ty))
    } else {
        ty
    })
}
