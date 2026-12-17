//! Native Layers operation registration. Every binding calls an inherent
//! service method with typed Rust arguments, without a second RPC router.
mod dispatch;
mod interface;
mod socket;

use crate::v5::{ci::CiService, service::HyperforgeService};
use anyhow::Result;
use futures::{stream::BoxStream, Stream, StreamExt};
use plexus::{raw, Failure, Server};
use plexus_ir::{Child, Field, Held, Ir, Method, Returns, Ty};
use schemars::JsonSchema;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
pub use socket::listen;
use std::{future::Future, sync::Arc};

type Events = BoxStream<'static, Result<Value, Failure>>;
type Handler = Arc<dyn Fn(Value) -> Result<Events, Failure> + Send + Sync>;

pub(crate) struct Place {
    ir: Ir,
    handlers: Vec<(&'static str, Handler)>,
}

impl Place {
    fn new(name: &str, doc: &str) -> Self {
        Self {
            ir: Ir {
                activation: name.into(),
                doc: doc.into(),
                context: None,
                methods: vec![],
                children: vec![],
                roles: vec![],
                types: vec![],
            },
            handlers: vec![],
        }
    }

    fn child(&mut self, name: &str, doc: &str, keyed: bool) {
        let keys = if keyed {
            vec![Field {
                name: "name".into(),
                ty: Some(Ty::Prim("string")),
                doc: "Registered pipeline name".into(),
                ..Field::default()
            }]
        } else {
            vec![]
        };
        self.ir.children.push(Child {
            name: name.into(),
            activation: name.into(),
            doc: doc.into(),
            held: Held::Fixed,
            keys,
            list: None,
            search: None,
            fails: keyed.then_some(Ty::Prim("json")),
        });
    }

    pub(crate) fn events<E: JsonSchema>(&mut self) -> Result<()> {
        interface::events::<E>(&mut self.ir.types)
    }

    pub(crate) fn bind<A, E, F, Fut, S>(
        &mut self,
        name: &'static str,
        doc: &str,
        call: F,
    ) -> Result<()>
    where
        A: DeserializeOwned + JsonSchema,
        E: Serialize + Send + 'static,
        F: Fn(A) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = S> + Send + 'static,
        S: Stream<Item = E> + Send + 'static,
    {
        let params = interface::params::<A>(&mut self.ir.types)?;
        self.ir.methods.push(Method {
            name: name.into(),
            doc: doc.trim().into(),
            params,
            returns: Returns::Stream(Ty::Named("event".into())),
            fails: Some(Ty::Prim("json")),
            input: None,
            progress: None,
            caller: None,
            grant: None,
            target: None,
            waits: true,
            companion: None,
        });
        self.handlers.push((
            name,
            Arc::new(move |value| {
                let args = serde_json::from_value(value)
                    .map_err(|_| failure("invalid-params", "invalid argument value"))?;
                let events = futures::stream::once(call(args)).flatten();
                Ok(events
                    .map(|e| serde_json::to_value(e).map_err(internal))
                    .boxed())
            }),
        ));
        Ok(())
    }

    fn install(&self, server: &mut Server, at: &str) -> Result<String> {
        let mut interface = self.ir.clone();
        interface.methods.push(Method {
            name: "schema".into(),
            doc: "Read this Layers interface or one method".into(),
            params: vec![Field {
                name: "method".into(),
                ty: Some(Ty::Option(Box::new(Ty::Prim("string")))),
                ..Field::default()
            }],
            returns: Returns::Stream(Ty::Prim("json")),
            fails: Some(Ty::Prim("json")),
            input: None,
            progress: None,
            caller: None,
            grant: None,
            target: None,
            waits: true,
            companion: None,
        });
        let text = interface.json_line();
        Ir::read(&text)?;
        server.describe(at, &text)?;
        for ((name, handler), method) in self.handlers.iter().zip(&self.ir.methods) {
            let name = *name;
            let handler = handler.clone();
            let fields = method.params.clone();
            server.stream(&format!("{at}.{name}"), move |params| {
                dispatch::run(name, handler.clone(), params, &fields)
            });
        }
        // Keep the public schema operation alongside native _ir discovery.
        let ir: Value = serde_json::from_str(&text)?;
        server.stream(&format!("{at}.schema"), move |params| {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Query {
                method: Option<String>,
            }
            let result = match serde_json::from_str::<Query>(params.get()) {
                Ok(Query { method: None }) => raw(&ir),
                Ok(Query { method: Some(name) }) => ir["methods"]
                    .as_array()
                    .and_then(|methods| methods.iter().find(|m| m["name"] == name))
                    .ok_or_else(|| failure("not-found", "unknown method"))
                    .and_then(raw),
                Err(_) => Err(failure("invalid-params", "expected optional method name")),
            };
            futures::stream::iter([result])
        });
        Ok(interface.hash())
    }
}

struct Catalog {
    root: Place,
    children: Vec<Place>,
    ci: CiService,
}

impl Catalog {
    fn new(service: &HyperforgeService) -> Result<Self> {
        let mut root = Place::new(
            "hyperforge",
            "Manage repositories, workspaces, releases and CI",
        );
        service.register_layers(&mut root)?;
        let mut children = vec![];
        macro_rules! child {
            ($name:ident,$doc:literal) => {{
                root.child(stringify!($name), $doc, false);
                let mut place = Place::new(stringify!($name), $doc);
                service.$name().register_layers(&mut place)?;
                children.push(place);
            }};
        }
        child!(orgs, "Organizations and credentials");
        child!(repos, "Repository management");
        child!(workspaces, "Workspace management and synchronization");
        child!(secrets, "Local secret storage");
        child!(build, "Builds, publishing and releases");
        child!(images, "Container images");
        let ci = service.ci();
        let mut place = Place::new("ci", "Pipelines declared in repositories");
        root.child("ci", &place.ir.doc, false);
        place.child("pipeline", "A registered pipeline", true);
        ci.register_layers(&mut place)?;
        children.push(place);
        Ok(Self { root, children, ci })
    }
    fn server(&self) -> Result<Arc<Server>> {
        let mut server = Server::new();

        let calls = Arc::new(tokio::sync::Semaphore::new(256));
        server.monitor_calls(move |_, _, _| {
            let permit = calls
                .clone()
                .try_acquire_owned()
                .map_err(|e| failure("too-many-calls", e))?;
            Ok(Some(Box::new(move |_| drop(permit))))
        });
        let hash = self.root.install(&mut server, "hyperforge")?;
        server.hello(&hash);
        for place in &self.children {
            place.install(&mut server, &format!("hyperforge.{}", place.ir.activation))?;
        }
        let ci = self.ci.clone();
        server.child("hyperforge.ci.pipeline", &["name"], move |ctx, at| {
            let ci = ci.clone();
            Box::pin(async move {
                let name = ctx.keys().text("name")?;
                let child = ci.pipeline(name).ok_or_else(|| {
                    failure("not-found", format!("no registered pipeline named {name}"))
                })?;
                let mut place = Place::new("pipeline", "Pipeline runs, stages and logs");
                child.register_layers(&mut place).map_err(internal)?;
                let mut server = Server::new();
                place.install(&mut server, &at).map_err(internal)?;
                Ok((server, at))
            })
        });
        Ok(Arc::new(server))
    }
}

/// Build an independent native endpoint, sharing the service's CI store.
pub fn server(service: &HyperforgeService) -> Result<Arc<Server>> {
    Catalog::new(service)?.server()
}

fn internal(error: impl ToString) -> Failure {
    failure("internal", error)
}
fn failure(code: &str, message: impl ToString) -> Failure {
    Failure {
        code: code.to_owned(),
        message: message.to_string(),
        data: None,
    }
}
