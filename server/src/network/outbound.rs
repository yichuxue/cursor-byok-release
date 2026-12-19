//! Single-use fixtures. All connections terminate on loopback; the simulated
//! proxies never resolve or forward a client-supplied address.
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::Arc,
    time::Duration,
};

use hudsucker::rustls::{
    crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection, StreamOwned,
};

use super::*;
use crate::store::{ProxyMode, ProxySettingsInput};

const LIMIT: Duration = Duration::from_secs(5);
const HOST: &str = "supplier.invalid";

async fn configured(address: &str) -> (tempfile::TempDir, Store) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("proxy.db").display());
    let store = Store::connect(&url).await.unwrap();
    store
        .set_proxy_settings(ProxySettingsInput {
            mode: ProxyMode::Custom,
            address: address.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    (directory, store)
}

#[tokio::test]
async fn changing_the_local_listener_blocks_cached_and_fresh_clients_until_corrected() {
    let (_directory, store) = configured("socks5h://127.0.0.1:15721").await;
    let clients = NetworkClients::new(store.clone());
    clients.provider_client(LIMIT).await.unwrap();
    clients.cursor_client().await.unwrap();
    clients.default_client().await.unwrap();
    store.set_proxy_port(15721).await.unwrap();
    assert!(matches!(
        clients.provider_client(LIMIT).await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        clients.cursor_client().await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        clients.default_client().await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        client_builder(&store).await,
        Err(Error::Config(_))
    ));
    clients.invalidate().await;
    assert!(matches!(
        clients.provider_client(LIMIT).await,
        Err(Error::Config(_))
    ));
    store.set_proxy_port(15722).await.unwrap();
    clients.provider_client(LIMIT).await.unwrap();
}

fn test_tls() -> (reqwest::Certificate, Arc<ServerConfig>) {
    let identity =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".into(), HOST.into()]).unwrap();
    let cert = identity.cert.der();
    let root = reqwest::Certificate::from_der(cert).unwrap();
    let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
    let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key.into())
        .unwrap();
    (root, Arc::new(server))
}

fn tls<S: Read + Write>(socket: S, config: Arc<ServerConfig>) -> StreamOwned<ServerConnection, S> {
    StreamOwned::new(ServerConnection::new(config).unwrap(), socket)
}

fn read_request(socket: &mut impl Read) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 8192);
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    String::from_utf8(bytes).unwrap()
}

fn serve_http_proxy(mut socket: impl Read + Write, server: Arc<ServerConfig>, port: u16) {
    let request = read_request(&mut socket);
    assert!(request.starts_with(&format!("CONNECT {HOST}:{port} HTTP/1.1\r\n")));
    socket
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .unwrap();
    socket.flush().unwrap();
    serve_supplier(socket, server, port);
}

fn serve_socks(
    mut socket: impl Read + Write,
    server: Arc<ServerConfig>,
    remote_dns: bool,
    port: u16,
) {
    let mut greeting = [0; 3];
    socket.read_exact(&mut greeting).unwrap();
    assert_eq!(greeting, [5, 1, 0]);
    socket.write_all(&[5, 0]).unwrap();
    let mut address = if remote_dns {
        let mut host = vec![5, 1, 0, 3, HOST.len() as u8];
        host.extend(HOST.as_bytes());
        host
    } else {
        vec![5, 1, 0, 1, 127, 0, 0, 1]
    };
    address.extend(port.to_be_bytes());
    let mut request = vec![0; address.len()];
    socket.read_exact(&mut request).unwrap();
    assert_eq!(request, address);
    socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
    serve_supplier(socket, server, port);
}

fn serve_supplier(socket: impl Read + Write, server: Arc<ServerConfig>, port: u16) {
    let mut supplier = tls(socket, server);
    let request = read_request(&mut supplier);
    assert!(request.starts_with("GET /v1/models HTTP/1.1\r\n"));
    assert!(request
        .to_lowercase()
        .contains(&format!("\r\nhost: {HOST}:{port}\r\n")));
    supplier
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
        .unwrap();
    supplier.flush().unwrap();
}

#[tokio::test]
async fn https_supplier_uses_the_selected_proxy_and_dns_mode() {
    for scheme in ["http", "https", "socks5", "socks5h"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let direct = TcpListener::bind("127.0.0.1:0").unwrap();
        direct.set_nonblocking(true).unwrap();
        let target = direct.local_addr().unwrap();
        let port = target.port();
        let (_directory, store) = configured(&format!("{scheme}://{address}")).await;
        let (root, server) = test_tls();
        let client = client_builder(&store)
            .await
            .unwrap()
            .resolve(HOST, target)
            .timeout(LIMIT)
            .tls_built_in_root_certs(false)
            .add_root_certificate(root)
            .build()
            .unwrap();
        let proxy = async move {
            let (socket, _) = tokio::time::timeout(LIMIT, listener.accept())
                .await
                .unwrap()
                .unwrap();
            let socket = socket.into_std().unwrap();
            tokio::task::spawn_blocking(move || {
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(LIMIT)).unwrap();
                socket.set_write_timeout(Some(LIMIT)).unwrap();
                match scheme {
                    "http" => serve_http_proxy(socket, server, port),
                    "https" => serve_http_proxy(tls(socket, server.clone()), server, port),
                    "socks5" | "socks5h" => serve_socks(socket, server, scheme == "socks5h", port),
                    _ => unreachable!(),
                }
            })
            .await
            .unwrap();
        };
        let request = client
            .get(format!("https://{HOST}:{port}/v1/models"))
            .send();
        let (response, ()) = tokio::join!(request, proxy);
        assert_eq!(response.unwrap().text().await.unwrap(), "ok", "{scheme}");
        assert_eq!(
            direct.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn unavailable_upstream_never_falls_back_to_a_direct_request() {
    let supplier = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = supplier.local_addr().unwrap();
    supplier.set_nonblocking(true).unwrap();
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (_directory, store) = configured(&format!("http://{}", proxy.local_addr().unwrap())).await;
    let client = client_builder(&store)
        .await
        .unwrap()
        .resolve(HOST, address)
        .timeout(LIMIT)
        .build()
        .unwrap();
    let request = client
        .get(format!("http://{HOST}:{}/v1/models", address.port()))
        .send();
    let (response, stopped) = tokio::join!(
        request,
        tokio::time::timeout(LIMIT, async {
            drop(proxy.accept().await.unwrap());
            drop(proxy);
        })
    );
    stopped.unwrap();
    assert!(response.is_err());
    assert_eq!(
        supplier.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
