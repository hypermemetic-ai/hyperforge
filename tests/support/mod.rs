//! Drive the real Layers connection in process, including stream credit,
//! keyed selection and terminal failures with structured diagnostics.
use futures::{stream::BoxStream, StreamExt};
use hyperforge::v5::service::HyperforgeService;
use serde_json::Value;

pub(crate) fn events(
    service: &HyperforgeService,
    method: &str,
    params: Value,
) -> BoxStream<'static, Value> {
    let (local, remote) = plexus::pair();
    let server = hyperforge::layers::server(service).unwrap();
    tokio::spawn(server.serve(remote));
    let (client, driver) = plexus::Connection::new(local, None);
    tokio::spawn(driver);
    let mut method = method.to_owned();
    if let ["ci", name, operation] = method.split('.').collect::<Vec<_>>().as_slice() {
        method = format!("ci.pipeline[name={name}].{operation}");
    }
    let mut args = serde_json::Map::new();
    for (name, value) in params.as_object().unwrap() {
        let key = match name.as_str() {
            "private" | "protected" => format!("is-{name}"),
            "import" => "import-repos".into(),
            _ => name.replace('_', "-"),
        };
        args.insert(key, value.clone());
    }
    let mut items = client
        .stream(&format!("hyperforge.{method}"), args)
        .unwrap();
    async_stream::stream! {
        let mut seen=Vec::new();
        while let Some(item)=items.next().await{
            match item{
                Ok(data)=>{let event:Value=serde_json::from_str(data.get()).unwrap(); seen.push(event.clone());yield event;},
                Err(plexus::Error::Failed(error))=>{
                    let data=error.data.as_ref().unwrap_or_else(||panic!("{method}: {error:?}"));
                    let value:Value=serde_json::from_str(data.get()).unwrap();
                    if let Some(errors)=value["errors"].as_array(){
                        for event in errors{yield event.clone();}
                    }else if value["type"].is_string() && !seen.contains(&value){yield value;}
                }
                Err(e)=>panic!("{method}: {e:?}"),
            }
        }
        drop(client);
    }.boxed()
}
