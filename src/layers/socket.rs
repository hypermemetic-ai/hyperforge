//! Loopback only. Refuse browser origins and DNS rebinding before Layers
//! receives the socket. Do not discard frames already read during upgrade.
use super::{Catalog, HyperforgeService};
use futures::{SinkExt, StreamExt};
use plexus::{bytes::Bytes, Channel};
use std::{io, sync::Arc, time::Duration};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        handshake::server::{ErrorResponse, Request, Response},
        protocol::WebSocketConfig,
        Message,
    },
};

fn denied(code: u16) -> ErrorResponse {
    Response::builder()
        .status(code)
        .body(None)
        .expect("fixed HTTP status")
}

pub async fn listen(listener: TcpListener, service: HyperforgeService) -> anyhow::Result<()> {
    let port = listener.local_addr()?.port();
    anyhow::ensure!(
        listener.local_addr()?.ip().is_loopback(),
        "loopback required"
    );
    let catalog = Arc::new(Catalog::new(&service)?);
    catalog.server()?;
    let slots = Arc::new(tokio::sync::Semaphore::new(256));
    loop {
        let (stream, _) = listener.accept().await?;
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let catalog = catalog.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let admit = move |req: &Request, res: Response| {
                if req.headers().contains_key("origin") {
                    return Err(denied(403));
                }
                let mut hosts = req.headers().get_all("host").iter();
                let host = hosts.next().and_then(|h| h.to_str().ok()).unwrap_or("");
                if hosts.next().is_some()
                    || ![format!("127.0.0.1:{port}"), format!("localhost:{port}")]
                        .iter()
                        .any(|allowed| allowed.eq_ignore_ascii_case(host))
                {
                    return Err(denied(421));
                }
                Ok(res)
            };
            let config = WebSocketConfig::default()
                .max_message_size(Some(16 << 20))
                .max_frame_size(Some(16 << 20))
                .write_buffer_size(0);
            let upgrade = accept_hdr_async_with_config(stream, admit, Some(config));
            let Ok(Ok(socket)) = tokio::time::timeout(Duration::from_secs(10), upgrade).await
            else {
                return;
            };
            let (sender, receiver) = socket.split();
            let send = sender
                .sink_map_err(io::Error::other)
                .with(|bytes: Bytes| async move {
                    let text = String::from_utf8(bytes.into()).map_err(io::Error::other)?;
                    Ok::<_, io::Error>(Message::Text(text.into()))
                });
            let receive = receiver
                .take_while(|m| futures::future::ready(!matches!(m, Ok(Message::Close(_)))))
                .filter_map(|m| async move {
                    match m {
                        Ok(Message::Text(t)) => Some(Ok(Bytes::from(t.to_string()))),
                        Ok(Message::Ping(_) | Message::Pong(_)) => None,
                        Ok(_) => Some(Err(io::ErrorKind::InvalidData.into())),
                        Err(e) => Some(Err(io::Error::other(e))),
                    }
                });
            match catalog.server() {
                Ok(server) => {
                    let _ = server.serve(Channel::new(send, receive)).await;
                }
                Err(error) => tracing::error!(%error,"Layers registration failed"),
            }
        });
    }
}
