//! Keep diagnostic failures until the operation has delivered its final report.
use super::{failure, interface, Handler};
use async_stream::try_stream;
use futures::{stream::BoxStream, StreamExt};
use plexus::{fail, raw, Failure, Raw};
use plexus_ir::{Field, Ty};
use serde::de::{self, MapAccess, Visitor};
use serde::Deserializer;
use serde_json::{json, Map, Value};

pub(super) fn run(
    method: &'static str,
    handler: Handler,
    params: Raw,
    fields: &[Field],
) -> BoxStream<'static, Result<Raw, Failure>> {
    let input = arguments(fields, &params);
    try_stream! {
        let mut events = handler(input?)?;
        let mut errors = Vec::new();
        let mut report_error = None;
        while let Some(item) = events.next().await {
            let event = item?;
            if is_diagnostic(&event) {
                errors.push(event);
            } else {
                if report_error.is_none() {report_error = report_failure(method,&event);}
                yield raw(&event)?;
            }
        }
        if let Some(error)=diagnostics(&errors).or(report_error) {Err(error)?;}
    }
    .boxed()
}

fn is_diagnostic(event: &Value) -> bool {
    matches!(
        event["type"].as_str(),
        Some(
            "error"
                | "bootstrap_failed"
                | "migrate_failed"
                | "mirror_failed"
                | "privatize_error"
                | "purge_error"
                | "push_remote_error"
        )
    )
}

fn diagnostics(errors: &[Value]) -> Option<Failure> {
    let first = errors.first()?;
    let code = first["code"]
        .as_str()
        .or_else(|| first["error_class"].as_str())
        .or_else(|| first["type"].as_str().filter(|name| *name != "error"))
        .unwrap_or("execution");
    let message = first["message"]
        .as_str()
        .unwrap_or("Hyperforge operation failed");
    Some(if errors.len() == 1 {
        fail(code, message, first)
    } else {
        fail(code, message, json!({"errors": errors}))
    })
}

// Keep reports and command output in the stream, including failures. A
// command may report a failure only through an exit code or summary. Avoid
// duplicating its stdout/stderr (potentially sensitive) in the error.
fn report_failure(method: &str, event: &Value) -> Option<Failure> {
    let name = event["type"].as_str()?;
    match name {
        "exec_output" => {
            let exit = event["exit_code"].as_i64().filter(|code| *code != 0)?;
            return Some(fail(
                "exec_failed",
                &format!("Command exited with status {exit}"),
                json!({"exit_code": exit}),
            ));
        }
        // Watching a failed run is a successful read. Starting or
        // triggering the stage that failed must fail the caller's command.
        "stage_finished" if matches!(method, "start" | "trigger") => {
            let code = match event["state"].as_str()? {
                "failed" => "stage_failed",
                "canceled" => "stage_canceled",
                _ => return None,
            };
            return Some(fail(
                code,
                event["reason"].as_str().unwrap_or("Stage did not succeed"),
                json!({"run": event["run"], "stage": event["stage"], "attempt": event["attempt"]}),
            ));
        }
        "validate_failed" => {}
        "member_git_result" | "sync_diff" if event["status"] == "errored" => {}
        "forge_delete_result" if event["status"] == "forge_delete_failed" => {}
        "forked" if event["state"] == "failed" => {}
        _ if (name.ends_with("_summary") || name == "workspace_sync_report")
            && (event["aborted"] == true
                || ["failed", "errored", "rejected", "unconfirmed"]
                    .iter()
                    .any(|field| {
                        let v = &event[*field];
                        v.as_u64().is_some_and(|n| n > 0)
                            || v.as_array().is_some_and(|a| !a.is_empty())
                    })) => {}
        _ => return None,
    }
    Some(fail(
        name,
        event["message"]
            .as_str()
            .unwrap_or("One or more operations failed"),
        event,
    ))
}

// Decode directly from Raw so duplicate switches cannot silently overwrite
// one another. Check the actual wire types even for callers other than Axon.
struct Arguments<'a>(&'a [Field]);

impl<'de> Visitor<'de> for Arguments<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("named arguments in a JSON object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Value, M::Error> {
        let mut result = Map::new();
        while let Some(name) = input.next_key::<String>()? {
            let Some(param) = self.0.iter().find(|field| field.name == name) else {
                return Err(de::Error::custom(format!("unknown argument {name}")));
            };
            let key = interface::key(&name);
            if result.contains_key(&key) {
                return Err(de::Error::custom(format!("duplicate argument {name}")));
            }
            let value: Value = input.next_value()?;
            if !param.ty.as_ref().is_some_and(|ty| accepts(ty, &value)) {
                return Err(de::Error::custom(format!("invalid type for {name}")));
            }
            result.insert(key, value);
        }
        for param in self.0 {
            if !matches!(param.ty, Some(Ty::Option(_)))
                && !result.contains_key(&interface::key(&param.name))
            {
                return Err(de::Error::custom(format!(
                    "missing argument {}",
                    param.name
                )));
            }
        }
        Ok(Value::Object(result))
    }
}

fn arguments(fields: &[Field], params: &Raw) -> Result<Value, Failure> {
    serde_json::Deserializer::from_str(params.get())
        .deserialize_map(Arguments(fields))
        .map_err(|e| failure("invalid-params", e))
}

fn accepts(ty: &Ty, value: &Value) -> bool {
    match ty {
        Ty::Option(inner) => value.is_null() || accepts(inner, value),
        Ty::List(inner) => value
            .as_array()
            .is_some_and(|items| items.iter().all(|v| accepts(inner, v))),
        Ty::Prim("json") => true,
        Ty::Prim("string") | Ty::Named(_) => value.is_string(),
        Ty::Prim("bool") => value.is_boolean(),
        Ty::Prim("u32") => value.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
        Ty::Prim("u64") => value.is_u64(),
        _ => false,
    }
}
