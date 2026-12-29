//! The way without the server: QUIC through the routers of both sides. QUIC only
//! carries the frames. Who is at the other end is proven by what is inside.
use crate::pipe::{Pipe, Safe};
use anyhow::{Context, Result};
use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::channel;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use wyrmdrop_core::random;
use wyrmdrop_core::secure::{FRAME, Role, Root};

const NAME: &str = "wyrmdrop";
const MOST: usize = 16;
/// How long both try before they stay with the server.
pub const TRY: Duration = Duration::from_secs(4);

pub struct Door {
    socket: UdpSocket,
    /// Where the other side may reach this one.
    pub addresses: Vec<SocketAddr>,
}
fn bind() -> Result<UdpSocket> {
    let six = || -> std::io::Result<Socket> {
        let s = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        s.set_only_v6(false)?;
        s.bind(&SockAddr::from(SocketAddr::from((
            Ipv6Addr::UNSPECIFIED,
            0,
        ))))?;
        Ok(s)
    };
    let four = || -> std::io::Result<Socket> {
        let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        s.bind(&SockAddr::from(SocketAddr::from((
            Ipv4Addr::UNSPECIFIED,
            0,
        ))))?;
        Ok(s)
    };
    let s = six().or_else(|_| four())?;
    // Large files need room, the system gives what it allows.
    let _ = s.set_recv_buffer_size(4 << 20);
    let _ = s.set_send_buffer_size(4 << 20);
    s.set_nonblocking(true)?;
    Ok(s.into())
}
/// The address in the form this socket takes.
fn fit(s: &UdpSocket, a: SocketAddr) -> SocketAddr {
    match a.ip() {
        IpAddr::V4(v4) if s.local_addr().is_ok_and(|l| l.is_ipv6()) => {
            (v4.to_ipv6_mapped(), a.port()).into()
        }
        _ => a,
    }
}
fn useful(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || a.is_broadcast())
        }
        // Link-local ones need to know the network card as well.
        IpAddr::V6(a) => {
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast())
                && !a.is_unicast_link_local()
        }
    }
}
impl Door {
    pub async fn open(server: &str, port: u16) -> Result<Self> {
        let socket = bind()?;
        let own = socket.local_addr()?.port();
        let cards = if_addrs::get_if_addrs().unwrap_or_default();
        let ips = cards.iter().map(|c| c.ip()).filter(|ip| useful(*ip));
        let mut addresses: Vec<_> = ips.map(|ip| SocketAddr::new(ip, own)).collect();
        if port != 0
            && let Some(a) = seen(&socket, server, port).await
        {
            addresses.insert(0, a)
        }
        addresses.dedup();
        addresses.truncate(MOST);
        Ok(Self { socket, addresses })
    }
}
/// Asks the server under which address it sees us.
async fn seen(s: &UdpSocket, server: &str, port: u16) -> Option<SocketAddr> {
    let name = server.split_once("://")?.1;
    let host = match name.strip_prefix('[') {
        Some(v6) => v6.split_once(']')?.0,
        None => name.split(':').next()?,
    };
    let s = tokio::net::UdpSocket::from_std(s.try_clone().ok()?).ok()?;
    let to: Vec<_> = tokio::net::lookup_host((host, port)).await.ok()?.collect();
    let mark: [u8; 16] = random().ok()?;
    let mut ask = [0; 64];
    ask[..8].copy_from_slice(b"wyrmdrop");
    ask[8..24].copy_from_slice(&mark);
    for _ in 0..3 {
        for a in &to {
            let std = SocketAddr::new(a.ip(), a.port());
            let v6 = s.local_addr().is_ok_and(|l| l.is_ipv6());
            let a = match std.ip() {
                IpAddr::V4(v4) if v6 => (v4.to_ipv6_mapped(), port).into(),
                _ => std,
            };
            let _ = s.send_to(&ask, a).await;
        }
        let mut b = [0; 64];
        if let Ok(Ok((n, _))) = timeout(Duration::from_millis(400), s.recv_from(&mut b)).await
            && n > 16
            && b[..16] == mark
        {
            let a: SocketAddr = std::str::from_utf8(&b[16..n]).ok()?.parse().ok()?;
            return useful(a.ip()).then_some(a);
        }
    }
    None
}
/// The certificate says nothing here, see above.
#[derive(Debug)]
struct Any;
impl ServerCertVerifier for Any {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 only".into()))
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}
fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.keep_alive_interval(Some(Duration::from_secs(4)));
    t.max_idle_timeout(Some(VarInt::from_u32(15_000).into()));
    t.stream_receive_window(VarInt::from_u32(16 << 20));
    t.receive_window(VarInt::from_u32(16 << 20));
    t.send_window(16 << 20);
    t.max_concurrent_bidi_streams(1u32.into());
    t.max_concurrent_uni_streams(0u32.into());
    Arc::new(t)
}
fn endpoint(s: UdpSocket, me: Role) -> Result<Endpoint> {
    let run = Arc::new(quinn::TokioRuntime);
    if me == Role::Sender {
        let mut e = Endpoint::new(Default::default(), None, s, run)?;
        let mut c = rustls::ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Any))
            .with_no_client_auth();
        c.alpn_protocols = vec![b"wyrmdrop/1".to_vec()];
        let c = quinn::crypto::rustls::QuicClientConfig::try_from(c)?;
        let mut c = quinn::ClientConfig::new(Arc::new(c));
        c.transport_config(transport());
        e.set_default_client_config(c);
        return Ok(e);
    }
    let cert = rcgen::generate_simple_self_signed([NAME.to_owned()])?;
    let key = PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
    let mut c = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())?;
    c.alpn_protocols = vec![b"wyrmdrop/1".to_vec()];
    let c = quinn::crypto::rustls::QuicServerConfig::try_from(c)?;
    let mut c = quinn::ServerConfig::with_crypto(Arc::new(c));
    c.transport_config(transport());
    Ok(Endpoint::new(Default::default(), Some(c), s, run)?)
}
fn pipe(e: Endpoint, c: Connection, mut to: SendStream, mut from: RecvStream) -> Pipe {
    let (send, mut rest) = channel::<Vec<u8>>(8);
    let (tell, frames) = channel(64);
    let done = tokio::spawn(async move {
        while let Some(b) = rest.recv().await {
            let n = (b.len() as u16).to_be_bytes();
            if to.write_all(&n).await.is_err() || to.write_all(&b).await.is_err() {
                return;
            }
        }
        // What was said last still arrives.
        let _ = to.finish();
        let _ = timeout(Duration::from_secs(3), to.stopped()).await;
        let _hold = (e, c);
    });
    tokio::spawn(async move {
        let mut n = [0; 2];
        while from.read_exact(&mut n).await.is_ok() {
            let n = u16::from_be_bytes(n) as usize;
            let mut b = vec![0; n];
            if n > FRAME || from.read_exact(&mut b).await.is_err() || tell.send(b).await.is_err() {
                break;
            }
        }
    });
    Pipe {
        to: send,
        from: frames,
        done,
    }
}
impl Door {
    /// Tries every address of the other side and gives back the first that works.
    pub async fn go(self, theirs: &[SocketAddr], me: Role, root: &Root, way: &str) -> Result<Safe> {
        let theirs = theirs.iter().filter(|a| useful(a.ip()) && a.port() >= 1024);
        let theirs: Vec<_> = theirs.take(MOST).map(|a| fit(&self.socket, *a)).collect();
        // Routers let in only what they have seen going out.
        let knock = self.socket.try_clone()?;
        let e = endpoint(self.socket, me)?;
        let to = theirs.clone();
        let knocking = async move {
            loop {
                for a in &to {
                    let _ = knock.send_to(&[0], a);
                }
                sleep(Duration::from_millis(150)).await
            }
        };
        let mut tries = JoinSet::new();
        let first = async {
            if me == Role::Sender {
                for a in theirs {
                    let (e, root, way) = (e.clone(), root.clone(), way.to_owned());
                    tries.spawn(async move {
                        let c = e.connect(a, NAME)?.await?;
                        let (to, from) = c.open_bi().await?;
                        Safe::start(pipe(e, c, to, from), &root, me, &way).await
                    });
                }
                while let Some(r) = tries.join_next().await {
                    if let Ok(Ok(s)) = r {
                        return Some(s);
                    }
                }
                return None;
            }
            loop {
                tokio::select! {
                    c = e.accept() => {
                        let (c, e) = (c?, e.clone());
                        let (root, way) = (root.clone(), way.to_owned());
                        if tries.len() < MOST {
                            tries.spawn(async move {
                                let c = c.await?;
                                let (to, from) = c.accept_bi().await?;
                                let mut s = Safe::start(pipe(e, c, to, from), &root, me, &way).await?;
                                // The sender may have several and says which one it takes.
                                use crate::pipe::Event::Message;
                                use wyrmdrop_core::wire::Inner::Way;
                                let m = s.hear().await?;
                                anyhow::ensure!(matches!(m, Message(Way { direct: true })));
                                Ok(s)
                            });
                        }
                    }
                    Some(r) = tries.join_next() => if let Ok(Ok(s)) = r { return Some(s) },
                }
            }
        };
        tokio::select! {
            s = first => s.context("Kein direkter Weg"),
            _ = knocking => unreachable!(),
        }
    }
}
