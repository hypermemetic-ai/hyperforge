//! Select the protocol once, after the transport admits the upgrade.
//! JSON-RPC messages start with an object (or a batch of objects). Layers
//! uses arrays starting with a numeric call ID. Pings stay in the transport.
use std::io;
use std::sync::{Arc, OnceLock};

use futures::{sink, stream};
use plexus::{bytes::Bytes, Channel};
use plexus_transport::{websocket::Connection, ConnectionHook, Hooks, Outbound, SocketLimits};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};

use super::Catalog;

pub(super) fn hooks(catalog: Arc<Catalog>, layers_only: bool) -> Hooks {
    Hooks::new(move |conn, _| {
        let socket = Socket {
            conn: conn.clone(),
            catalog: catalog.clone(),
            layers: OnceLock::new(),
        };
        if layers_only {
            socket.layers.get_or_init(|| Some(socket.open()));
        }
        Some(Arc::new(socket))
    })
}

struct Socket {
    conn: Arc<Connection>,
    catalog: Arc<Catalog>,
    layers: OnceLock<Option<Ingress>>,
}

// Bound both the number and the total size of pending frames. This leaves
// room for bursts of small credits without queuing a full-size message per slot.
struct Ingress {
    tx: mpsc::Sender<(Bytes, OwnedSemaphorePermit)>,
    budget: Arc<Semaphore>,
}

impl Ingress {
    fn enqueue(&self, frame: &[u8]) -> Option<()> {
        let size = u32::try_from(frame.len()).ok()?;
        let permit = self.budget.clone().try_acquire_many_owned(size).ok()?;
        self.tx
            .try_send((Bytes::copy_from_slice(frame), permit))
            .ok()
    }
}

impl ConnectionHook for Socket {
    fn on_frame(&self, frame: &[u8]) -> bool {
        let Some(inbound) = self
            .layers
            .get_or_init(|| is_layers(frame).then(|| self.open()))
        else {
            return false;
        };
        // The hook runs on the transport reader. It must never wait for
        // space or silently drop a credit, cancellation or opening frame.
        if inbound.enqueue(frame).is_none() {
            self.conn.close();
        }
        true
    }

    fn on_close(&self) {
        self.conn.close();
    }
}

fn is_layers(frame: &[u8]) -> bool {
    let mut bytes = frame.iter().filter(|b| !b.is_ascii_whitespace());
    bytes.next() == Some(&b'[') && bytes.next().is_some_and(u8::is_ascii_digit)
}

impl Socket {
    fn open(&self) -> Ingress {
        let limits = SocketLimits::default();
        let (tx, rx) = mpsc::channel(limits.queue);
        let catalog = self.catalog.clone();
        let conn = self.conn.clone();
        tokio::spawn(async move {
            if let Some(writer) = conn.writer() {
                let send = sink::unfold(writer, |writer, frame: Bytes| async move {
                    let text = String::from_utf8(frame.into())
                        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
                    writer
                        .send(Outbound::Text(text))
                        .await
                        .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                    Ok(writer)
                });
                let receive = stream::unfold(rx, |mut rx| async move {
                    rx.recv().await.map(|(frame, _permit)| (Ok(frame), rx))
                });
                match catalog.server(conn.calls().clone()) {
                    Ok(server) => tokio::select! {
                        _ = conn.closed() => {},
                        result = server.serve(Channel::new(send, receive)) => {
                            if let Err(e) = result {
                                tracing::debug!(kind = ?e.kind(), "Layers connection ended");
                            }
                        }
                    },
                    Err(e) => tracing::error!("could not serve Layers: {e}"),
                }
            }
            conn.close();
        });
        Ingress {
            tx,
            budget: Arc::new(Semaphore::new(limits.max_message_size)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_numeric_arrays_select_layers() {
        for native in [
            br#"[1,1,["hyperforge._hash"]]"#.as_slice(),
            b" \n[ 12,6,1]",
            b"[0,0,{}]",
        ] {
            assert!(is_layers(native));
        }
        for legacy in [br#"{"id":1}"#.as_slice(), br#" [ {"id":1} ]"#, b"[]", b""] {
            assert!(!is_layers(legacy));
        }
    }
}
