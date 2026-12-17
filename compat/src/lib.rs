//! Serve a legacy Plexus 0.7 activation tree over Plexus Layers.
//!
//! A single describe pass at startup covers the fixed namespaces. The same
//! service handles both protocols, without duplicating the underlying operation handlers.
mod dispatch;
mod interface;
mod socket;

use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use plexus::{Failure, Server};
use plexus_core::plexus::{ChildRouter, DynamicHub as DynamicService, PluginSchema};
use plexus_ir::Field;
use plexus_transport::{ConnectionCalls, Hooks};

type Service = Arc<dyn ChildRouter>;

/// Attach to the local service after the WebSocket admission checks. With
/// `layers_only`, a client can await the hello before opening its first call.
pub async fn hooks(service: Arc<DynamicService>, root: &str, layers_only: bool) -> Result<Hooks> {
    ensure!(!root.is_empty(), "a root namespace is required");
    let router = service
        .get_child(root)
        .await
        .context("missing root service")?;
    let schema = router.router_schema().context("missing root schema")?;
    let mut places = vec![Place::new(root.to_owned(), schema, false)?];
    ensure!(!places[0].keyed, "dynamic root children are unsupported");
    let mut pipelines = None;
    for (path, schema) in router.router_static_child_schemas() {
        let place = Place::new(format!("{root}.{path}"), schema, false)?;
        if place.keyed {
            ensure!(
                root == "hyperforge" && path == "ci",
                "unexpected dynamic child of {path}"
            );
            // Dynamic instances dispatch on the selected child itself. Do
            // not install this local-only route on an identity-gated service.
            ensure!(
                service.gate().is_none() && service.scope_registry().is_none(),
                "pipeline selection requires a local service"
            );
            let ci = router
                .get_child(&path)
                .await
                .context("missing ci service")?;
            pipelines = Some((format!("{}.pipeline", place.at), Arc::from(ci)));
        }
        places.push(place);
    }
    Ok(socket::hooks(
        Arc::new(Catalog {
            service,
            places,
            pipelines,
        }),
        layers_only,
    ))
}

struct Catalog {
    service: Service,
    places: Vec<Place>,
    pipelines: Option<(String, Service)>,
}

impl Catalog {
    fn server(&self, calls: ConnectionCalls) -> Result<Arc<Server>> {
        let mut server = Server::new();
        server.hello(&self.places[0].hash);
        // Every invocation holds its permit until completion or cancellation.
        server.monitor_calls(move |_, _, _| {
            let permit = calls.try_open().map_err(|e| failure("too-many-calls", e))?;
            Ok(Some(Box::new(move |_| drop(permit))))
        });
        for place in &self.places {
            place.install(&mut server, &self.service)?;
        }
        if let Some((at, ci)) = &self.pipelines {
            let ci = ci.clone();
            server.child(at, &["name"], move |ctx, at| {
                let ci = ci.clone();
                Box::pin(async move {
                    let name = ctx.keys().text("name")?;
                    // The registry can change while the daemon runs. Select
                    // once per call, keeping the key as data. A legal pipeline
                    // name (e.g. "QA-1") need not be a legal v5 method path.
                    let pipeline = ci.get_child(name).await.ok_or_else(|| {
                        failure("not-found", format!("no registered pipeline named {name}"))
                    })?;
                    let schema = pipeline
                        .router_schema()
                        .context("missing pipeline schema")
                        .map_err(internal)?;
                    let mut selected = Server::new();
                    let place = Place::new(at.clone(), schema, true).map_err(internal)?;
                    place
                        .install(&mut selected, &Arc::from(pipeline))
                        .map_err(internal)?;
                    Ok((selected, at))
                })
            });
        }
        Ok(Arc::new(server))
    }
}

struct Place {
    at: String,
    hash: String,
    ir: String,
    methods: Vec<Arc<Operation>>,
    keyed: bool,
}

struct Operation {
    hyperforge: bool,
    name: String,
    path: String,
    params: Vec<Field>,
}

impl Place {
    fn new(at: String, mut schema: PluginSchema, selected: bool) -> Result<Self> {
        // v5 uses a pipeline's registered name for its namespace. In Layers
        // that name is an address key. Generated clients bind against one
        // stable interface across all instances of the declared child.
        if selected {
            "pipeline".clone_into(&mut schema.namespace);
        }
        let hyperforge = at.split('.').next() == Some("hyperforge");
        let ir =
            interface::describe(&schema, hyperforge).with_context(|| format!("describing {at}"))?;
        let keyed = ir.children.iter().any(|child| !child.keys.is_empty());
        let text = ir.json_line();
        let hash = ir.hash();
        let methods = ir
            .methods
            .into_iter()
            .map(|method| {
                Arc::new(Operation {
                    hyperforge,
                    path: if selected {
                        method.name.clone()
                    } else {
                        format!("{at}.{}", method.name)
                    },
                    name: method.name,
                    params: method.params,
                })
            })
            .collect();
        Ok(Self {
            at,
            hash,
            ir: text,
            methods,
            keyed,
        })
    }

    fn install(&self, server: &mut Server, service: &Service) -> Result<()> {
        server.describe(&self.at, &self.ir)?;
        for method in &self.methods {
            let operation = method.clone();
            let service = service.clone();
            server.stream(&format!("{}.{}", self.at, method.name), move |params| {
                dispatch::run(service.clone(), operation.clone(), params)
            });
        }
        Ok(())
    }
}

fn internal(error: anyhow::Error) -> Failure {
    failure("internal", error)
}

fn failure(code: &str, message: impl ToString) -> Failure {
    Failure {
        code: code.to_owned(),
        message: message.to_string(),
        data: None,
    }
}
