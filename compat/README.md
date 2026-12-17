# plexus-legacy-layers

A migration bridge for trusted local Plexus 0.7 services. It adds Layers
discovery and streaming to the old WebSocket transport. The native Hyperforge
binary does not link this crate.

1. Register the old activation on a dynamic service and wrap it in an Arc.
2. Await `plexus_legacy_layers::hooks(service.clone(), "echo", false)`.
3. Attach the hooks to the transport builder after configuring admission.
   The root string must match the registered namespace. Pass true to send
   the Layers greeting immediately on a Layers-only listener.

See `tests/bridge.rs` for a running example. Use `cargo test -p plexus-legacy-layers`
from the workspace. The test uses a disposable loopback port and requires
Axon and Synapse on PATH.

The bridge supports fixed namespaces, named arguments and JSON event streams.
The keyed CI extension handles one local `ci.pipeline[name=...]` child. It
refuses gated dynamic dispatch. Input streams and interactive requests are
unsupported. Hyperforge's original diagnostic rules and flag aliases are
retained for its legacy namespace.
