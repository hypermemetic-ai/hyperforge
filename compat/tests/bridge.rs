//! A standalone legacy service with no Hyperforge implementation dependency.
use plexus_core::{activations::echo::EchoActivation, plexus::DynamicHub as DynamicService};
use plexus_transport::TransportServer;
use std::{sync::Arc, time::Duration};
use tokio::process::Command;

#[tokio::test]
async fn both_protocols_reach_a_legacy_activation() -> anyhow::Result<()> {
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))?
        .local_addr()?
        .port();
    let service = Arc::new(DynamicService::new("legacy").register(EchoActivation::new()));
    let hooks = plexus_legacy_layers::hooks(service.clone(), "echo", false).await?;
    let transport = TransportServer::builder(service, |service| {
        DynamicService::arc_into_rpc_module(service).map_err(|e| anyhow::anyhow!("{e}"))
    })
    .with_websocket(port)
    .with_hooks(hooks)
    .with_allowed_hosts(plexus_transport::host::loopback_hosts(port))
    .with_allowed_origins(["https://no-browser.invalid"])
    .without_registry()
    .build()
    .await?;
    let server = tokio::spawn(async move { transport.serve().await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    for exe in ["axon", "synapse"] {
        let mut cli = Command::new(exe);
        cli.args(["-j", "-P", &port.to_string()]);
        if exe == "synapse" {
            cli.args(["--no-hold", "--reconnect-for", "0", "legacy"]);
        }
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            cli.args(["echo", "once", "--message", "bridge-check"])
                .kill_on_drop(true)
                .output(),
        )
        .await??;
        assert!(result.status.success(), "{exe}: {result:?}");
        assert!(String::from_utf8(result.stdout)?.contains("bridge-check"));
    }
    server.abort();
    Ok(())
}
