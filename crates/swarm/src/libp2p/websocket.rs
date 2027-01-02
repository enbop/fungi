//! Dial-only WebSocket transport for explicitly configured relay endpoints.
//! ConfiguredDns checks the complete endpoint before DNS or HTTP CONNECT.
use super::{dns::Direct, relay::RelayTransportKind};
use http::Uri;
use hyper_util::client::{
    legacy::connect::{HttpConnector, proxy::Tunnel},
    proxy::matcher::Matcher,
};
use libp2p::{
    Multiaddr, Transport,
    core::{
        muxing::StreamMuxerBox,
        transport::{DialOpts, ListenerId, TransportError, TransportEvent},
        upgrade::Version,
    },
    futures::{
        SinkExt, StreamExt,
        future::{BoxFuture, ready},
        stream::FuturesUnordered,
    },
    identity::Keypair,
    multiaddr::Protocol,
    noise, yamux,
};
use rw_stream_sink::RwStreamSink;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    Connector as TlsConnector, client_async_tls_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tower_service::Service;

pub(super) use fungi_util::address_policy::has_websocket;

pub(super) fn kind(addr: &Multiaddr) -> Option<RelayTransportKind> {
    if let Err(error) = fungi_util::address_policy::validate_websocket_relay(addr) {
        log::warn!("Ignoring unsupported WebSocket relay {addr}: {error}");
        return None;
    }
    match crate::address_transport_kind(addr) {
        crate::AddressTransportKind::Ws => Some(RelayTransportKind::Ws),
        crate::AddressTransportKind::Wss => Some(RelayTransportKind::Wss),
        _ => None,
    }
}

pub(super) fn denied() -> TransportError<io::Error> {
    TransportError::Other(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "WebSocket relay address or proxy route not permitted",
    ))
}

pub(super) fn client(key: &Keypair, secure: bool) -> anyhow::Result<Direct> {
    let tls = if secure {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        let config = rustls::ClientConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        TlsConnector::Rustls(config.into())
    } else {
        TlsConnector::Plain
    };
    let ws = Connector {
        secure,
        route: Route::from_env(),
    }
    .and_then(move |(tcp, url), _| handshake(tcp, url, tls.clone()));
    Ok(ws
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)))
        .boxed())
}

async fn handshake(
    tcp: TcpStream,
    url: String,
    tls: TlsConnector,
) -> io::Result<impl libp2p::futures::AsyncRead + libp2p::futures::AsyncWrite + Unpin> {
    // libp2p-websocket 0.45 only applies max_data_size to listeners.
    // Use a single client handshake with explicit limits and no redirects.
    let (ws, _) = client_async_tls_with_config(url, tcp, Some(limits()), Some(tls))
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;
    let binary = ws
        .filter_map(|message| {
            ready(match message {
                Ok(Message::Binary(data)) => Some(Ok(data.to_vec())),
                Ok(Message::Text(_)) => Some(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected binary WebSocket data",
                ))),
                Ok(_) => None,
                Err(e) => Some(Err(io::Error::other(e))),
            })
        })
        .sink_map_err(io::Error::other)
        .with(|data: Vec<u8>| ready(Ok::<_, io::Error>(Message::binary(data))));
    Ok(RwStreamSink::new(binary))
}

fn limits() -> WebSocketConfig {
    const MAX_DATA: usize = 1024 * 1024;
    WebSocketConfig::default()
        .max_frame_size(Some(MAX_DATA))
        .max_message_size(Some(MAX_DATA))
}

enum Route {
    Direct,
    Proxy(Matcher),
    Denied,
}

impl Route {
    fn from_env() -> Self {
        let configured = [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
            "WSS_PROXY",
            "wss_proxy",
            "WS_PROXY",
            "ws_proxy",
        ]
        .iter()
        .any(|k| std::env::var_os(k).is_some());
        let mode = std::env::var_os("FUNGI_WSS_MODE");
        match (
            mode.as_deref().map(|s| s.to_str().unwrap_or("")),
            configured,
        ) {
            (None | Some("direct"), false) => Self::Direct,
            (None | Some("proxy"), _) => Self::Proxy(Matcher::from_env()),
            _ => Self::Denied,
        }
    }
}

// Serial connects let one stalled address exhaust the whole carrier deadline.
// Stagger only TCP, in resolver order. Bound the number of sockets and drop
// all outstanding attempts before starting TLS/Noise on the winning stream.
async fn connect_direct(
    attempts: impl Iterator<Item = impl Future<Output = io::Result<TcpStream>>>,
) -> io::Result<TcpStream> {
    let mut attempts = attempts.take(16).peekable();
    let mut pending = FuturesUnordered::new();
    let mut last = io::Error::new(io::ErrorKind::AddrNotAvailable, "no matching DNS address");
    loop {
        if let Some(attempt) = attempts.next() {
            pending.push(attempt);
        }
        tokio::select! {
            biased;
            result = pending.next() => match result {
                Some(Ok(stream)) => return Ok(stream),
                Some(Err(error)) => last = error,
                None => return Err(last),
            },
            _ = tokio::time::sleep(Duration::from_millis(250)), if attempts.peek().is_some() => {}
        }
    }
}

struct Connector {
    secure: bool,
    route: Route,
}

impl Transport for Connector {
    type Output = (TcpStream, String);
    type Error = io::Error;
    type Dial = BoxFuture<'static, io::Result<Self::Output>>;
    type ListenerUpgrade = Self::Dial;

    fn listen_on(
        &mut self,
        _: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<io::Error>> {
        Err(TransportError::MultiaddrNotSupported(addr))
    }

    fn remove_listener(&mut self, _: ListenerId) -> bool {
        false
    }

    fn poll(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, io::Error>> {
        Poll::Pending
    }

    fn dial(
        &mut self,
        addr: Multiaddr,
        _: DialOpts,
    ) -> Result<Self::Dial, TransportError<io::Error>> {
        let mut parts = addr.iter();
        let (host, family) = match parts.next() {
            Some(Protocol::Ip4(ip)) => (ip.to_string(), None),
            Some(Protocol::Dns(h)) => (h.into_owned(), None),
            Some(Protocol::Dns4(h)) => (h.into_owned(), Some(true)),
            Some(Protocol::Dns6(h)) => (h.into_owned(), Some(false)),
            _ => return Err(denied()),
        };
        let Some(Protocol::Tcp(port)) = parts.next() else {
            return Err(denied());
        };
        let scheme = if self.secure { "wss" } else { "ws" };
        let url = format!("{scheme}://{host}:{port}/");
        match &self.route {
            Route::Direct => Ok(Box::pin(async move {
                let attempts = tokio::net::lookup_host((host.as_str(), port))
                    .await?
                    .filter(|a| family.is_none_or(|v4| a.is_ipv4() == v4))
                    .map(TcpStream::connect);
                Ok((connect_direct(attempts).await?, url))
            })),
            // CONNECT delegates DNS to the proxy and cannot enforce DNS4/DNS6.
            Route::Proxy(matcher) if family.is_none() => {
                let scheme = if self.secure { "https" } else { "http" };
                let uri: Uri = format!("{scheme}://{host}:{port}/")
                    .parse()
                    .map_err(|_| denied())?;
                let proxy = matcher
                    .intercept(&uri)
                    .filter(|p| p.uri().scheme_str() == Some("http"))
                    .ok_or_else(denied)?;
                let mut tunnel = Tunnel::new(proxy.uri().clone(), HttpConnector::new());
                if let Some(auth) = proxy.basic_auth() {
                    tunnel = tunnel.with_auth(auth.clone());
                }
                Ok(Box::pin(async move {
                    let stream = tunnel.call(uri).await.map_err(io::Error::other)?;
                    Ok((stream.into_inner(), url))
                }))
            }
            _ => Err(denied()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::core::Endpoint;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        time::timeout,
    };

    fn opts() -> DialOpts {
        DialOpts {
            role: Endpoint::Dialer,
            port_use: Default::default(),
        }
    }

    #[tokio::test]
    async fn direct_connect_advances_past_stalls_and_drops_losers() -> anyhow::Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let attempts = (0..4).map(|n| {
            let tx = tx.clone();
            async move {
                tx.send(n).unwrap();
                match n {
                    0 | 1 => std::future::pending().await,
                    2 => TcpStream::connect(addr).await,
                    _ => panic!("unnecessary connection"),
                }
            }
        });
        let stream = timeout(Duration::from_secs(5), connect_direct(attempts)).await??;
        assert_eq!(stream.peer_addr()?, addr);
        drop(tx);
        assert_eq!(rx.try_recv()?, 0);
        assert_eq!(rx.try_recv()?, 1);
        assert_eq!(rx.try_recv()?, 2);
        assert!(rx.is_closed());
        Ok(())
    }

    #[tokio::test]
    async fn direct_connect_bounds_attempts_and_reports_errors() {
        let mut started = 0;
        let attempts = (0..20).map(|_| {
            started += 1;
            std::future::ready(Err(io::Error::from(io::ErrorKind::ConnectionRefused)))
        });
        assert_eq!(
            connect_direct(attempts).await.unwrap_err().kind(),
            io::ErrorKind::ConnectionRefused
        );
        assert_eq!(started, 16);
        let empty = std::iter::empty::<std::future::Ready<io::Result<TcpStream>>>();
        assert_eq!(
            connect_direct(empty).await.unwrap_err().kind(),
            io::ErrorKind::AddrNotAvailable
        );
    }

    #[test]
    fn proxy_requires_an_applicable_http_tunnel() {
        for matcher in [
            Matcher::builder().build_strict().unwrap(),
            Matcher::builder()
                .https("http://127.0.0.1:1234")
                .no("relay.test")
                .build_strict()
                .unwrap(),
            Matcher::builder()
                .https("https://127.0.0.1:1234")
                .build_strict()
                .unwrap(),
        ] {
            let mut tcp = Connector {
                secure: true,
                route: Route::Proxy(matcher),
            };
            let addr = "/dns/relay.test/tcp/443".parse().unwrap();
            assert!(
                matches!(tcp.dial(addr, opts()), Err(TransportError::Other(e)) if e.kind()==io::ErrorKind::PermissionDenied)
            );
        }
    }

    #[tokio::test]
    async fn websocket_limits_apply_per_message_not_per_stream() -> anyhow::Result<()> {
        use libp2p::futures::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio_tungstenite::tungstenite::{
            Error,
            error::CapacityError,
            protocol::frame::{
                FrameHeader,
                coding::{Data, OpCode},
            },
        };
        const LIMIT: usize = 1024 * 1024;
        const OVERSIZE: usize = LIMIT + 1;
        assert_eq!(limits().max_message_size, Some(LIMIT));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let client = async {
            let mut io = handshake(
                TcpStream::connect(addr).await?,
                format!("ws://{addr}/"),
                TlsConnector::Plain,
            )
            .await?;
            let mut data = vec![0; 64 * 1024];
            for n in 0..64u8 {
                io.read_exact(&mut data).await?;
                assert!(data.iter().all(|&b| b == n));
                io.write_all(&data).await?;
                io.flush().await?;
            }
            let err = io.read_exact(&mut data).await.unwrap_err();
            assert!(matches!(
                err.get_ref().and_then(|e| e.downcast_ref::<Error>()),
                Some(Error::Capacity(CapacityError::MessageTooLong {
                    size: OVERSIZE,
                    max_size: LIMIT
                }))
            ));
            Ok::<_, anyhow::Error>(())
        };
        let server = async {
            let mut ws = tokio_tungstenite::accept_async(listener.accept().await?.0).await?;
            for n in 0..64u8 {
                let msg = Message::binary(vec![n; 64 * 1024]);
                ws.send(msg.clone()).await?;
                assert_eq!(ws.next().await.unwrap()?, msg);
            }
            // Tungstenite rejects an oversized frame as soon as it reads the header.
            // Sending the body would race the client closing the connection.
            let mut header = Vec::new();
            FrameHeader {
                opcode: OpCode::Data(Data::Binary),
                ..Default::default()
            }
            .format(OVERSIZE as u64, &mut header)?;
            ws.get_mut().write_all(&header).await?;
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(10), async {
            tokio::try_join!(client, server)
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn refused_connect_does_not_retry_direct() -> anyhow::Result<()> {
        check_proxy(false).await
    }

    #[tokio::test]
    async fn connect_accepts_a_split_status_line() -> anyhow::Result<()> {
        check_proxy(true).await
    }

    async fn check_proxy(accept: bool) -> anyhow::Result<()> {
        let target = TcpListener::bind("127.0.0.1:0").await?;
        let port = target.local_addr()?.port();
        let proxy = TcpListener::bind("127.0.0.1:0").await?;
        let matcher = Matcher::builder()
            .https(format!("http://{}", proxy.local_addr()?))
            .build_strict()
            .unwrap();
        let mut tcp = Connector {
            secure: true,
            route: Route::Proxy(matcher),
        };
        let addr = format!("/dns/localhost/tcp/{port}").parse()?;
        let dial = tcp.dial(addr, opts())?;
        let respond = async {
            let (mut stream, _) = proxy.accept().await?;
            let mut data = Vec::new();
            while !data.ends_with(b"\r\n\r\n") {
                assert!(data.len() < 1024);
                data.push(stream.read_u8().await?);
            }
            assert!(data.starts_with(format!("CONNECT localhost:{port} HTTP/1.1\r\n").as_bytes()));
            if accept {
                stream.write_all(b"HTTP/1.").await?;
                tokio::time::sleep(Duration::from_millis(50)).await;
                stream
                    .write_all(b"1 200 Connection Established\r\nVia: 1.1 local\r\n\r\n")
                    .await
            } else {
                stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await
            }
        };
        let (result, sent) = timeout(Duration::from_secs(5), async {
            tokio::join!(dial, respond)
        })
        .await?;
        sent?;
        assert_eq!(result.is_ok(), accept);
        assert!(
            timeout(Duration::from_millis(50), target.accept())
                .await
                .is_err()
        );
        Ok(())
    }
}
