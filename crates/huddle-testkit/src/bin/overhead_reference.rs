//! `huddle-overhead-reference <upstream> <ca dir>`: the reference the router overhead gate measures
//! against, in a process of its own. A plain relay and a TLS twin to `<upstream>`, the twin serving
//! a leaf for api.anthropic.com from the CA in `<ca dir>`. Prints `ready <pid> <relay> <twin>`, then
//! runs until stdin closes.

use std::error::Error;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;

use huddle_pki::ca;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

trait Conn: Read + Write + Send {}
impl<T: Read + Write + Send> Conn for T {}

#[derive(Debug)]
struct FixedCert(Arc<CertifiedKey>);
impl ResolvesServerCert for FixedCert {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0))
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(upstream), Some(ca_dir)) = (args.next(), args.next()) else {
        return Err("usage: huddle-overhead-reference <upstream> <ca dir>".into());
    };
    let upstream = upstream.to_string_lossy().into_owned();
    let ca_dir = PathBuf::from(ca_dir);
    let relay = TcpListener::bind("127.0.0.1:0")?;
    let twin = TcpListener::bind("127.0.0.1:0")?;
    let ca = ca::load_or_create(&ca_dir, SystemTime::now())?;
    let leaf = ca.leaf("api.anthropic.com", SystemTime::now())?;
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(FixedCert(leaf.certified.clone()))),
    );
    let relay_addr = relay.local_addr()?.to_string();
    let twin_addr = twin.local_addr()?.to_string();
    {
        let upstream = upstream.clone();
        thread::spawn(move || accept_relay(relay, upstream));
    }
    thread::spawn(move || accept_twin(twin, config, upstream));
    println!("ready {} {relay_addr} {twin_addr}", std::process::id());
    io::stdout().flush()?;
    let mut sink = [0u8; 16];
    while io::stdin().read(&mut sink).unwrap_or(0) > 0 {}
    Ok(())
}

fn accept_relay(listener: TcpListener, upstream: String) {
    for client in listener.incoming() {
        let Ok(client) = client else { return };
        let upstream = upstream.clone();
        thread::spawn(move || {
            let Ok(server) = TcpStream::connect(&upstream) else {
                return;
            };
            copy_both(Box::new(client), Box::new(server));
        });
    }
}

fn accept_twin(listener: TcpListener, config: Arc<ServerConfig>, upstream: String) {
    for client in listener.incoming() {
        let Ok(tcp) = client else { return };
        let config = Arc::clone(&config);
        let upstream = upstream.clone();
        thread::spawn(move || {
            let Ok(server) = TcpStream::connect(&upstream) else {
                return;
            };
            let Ok(conn) = ServerConnection::new(config) else {
                return;
            };
            let tls = StreamOwned::new(conn, tcp);
            copy_both(Box::new(tls), Box::new(server));
        });
    }
}

fn copy_both(mut a: Box<dyn Conn>, mut b: Box<dyn Conn>) {
    // One thread each way would need a split; a sequential request then response is what these connections do.
    let _ = forward_request(&mut a, &mut b);
    let _ = io::copy(&mut b, &mut a);
}

fn forward_request(a: &mut Box<dyn Conn>, b: &mut Box<dyn Conn>) -> io::Result<()> {
    let mut reader = BufReader::new(a);
    let mut head = Vec::new();
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        head.extend_from_slice(line.as_bytes());
        if line == "\r\n" {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = rest.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    b.write_all(&head)?;
    b.write_all(&body)?;
    b.flush()
}
