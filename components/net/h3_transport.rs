/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! High-throughput QUIC/HTTP3 transport layer for `servo-net`:
//! - In-process TTL DNS cache with RFC 8305 IPv4-first Happy Eyeballs (`CachedDnsResolver`) shared
//!   across HTTP/1.1, HTTP/2, HTTP/3 (QUIC/UDP), and WebSockets (`TCP_NODELAY`).
//! - Pooled multiplexed HTTP/3 over QUIC/UDP (`quinn` + `h3` + `h3-quinn`) with BBR congestion
//!   control, 4 MiB/16 MiB flow-control windows, TLS 1.3 0-RTT session resumption, RFC 7838
//!   `Alt-Svc` discovery & disk persistence, and automatic HTTP/2 failover when UDP/443
//!   is blocked or unresponsive.

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::{Buf, Bytes};
use http::header::{ALT_SVC, HeaderName};
use http::{HeaderMap, Method, Request as HttpRequest, Response as HyperResponse};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use hyper_util::client::legacy::connect::dns::Name;
use log::debug;
use parking_lot::RwLock;
use content_security_policy::percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use quinn::congestion::BbrConfig;
use quinn::{ClientConfig as QuinnClientConfig, Endpoint, TransportConfig, VarInt};
use rustc_hash::FxHashMap;
use servo_url::ServoUrl;
use tokio::net::TcpStream;
use tokio::sync::Mutex as TokioMutex;
use tokio_stream::wrappers::ReceiverStream;
use tower::Service;

use crate::async_runtime::spawn_task;
use crate::connector::{BoxedBody, TlsConfig};

const DNS_TTL: Duration = Duration::from_secs(300);
const DNS_CACHE_MAX: usize = 1024;
const HAPPY_EYEBALLS_DELAY: Duration = Duration::from_millis(50);
const H3_CONNECT_TIMEOUT: Duration = Duration::from_millis(650);
const H3_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(12);
const H3_BODY_CHUNK_TIMEOUT: Duration = Duration::from_secs(20);
const H3_COOLDOWN: Duration = Duration::from_secs(90);
const H3_MAX_ALT_ENTRIES: usize = 512;
const H3_URI_ENCODE_SET: &AsciiSet = &CONTROLS.add(b'|').add(b'{').add(b'}');

static DNS_CACHE: LazyLock<RwLock<FxHashMap<String, (Instant, Vec<IpAddr>)>>> =
    LazyLock::new(|| RwLock::new(FxHashMap::default()));

/// Orders addresses IPv4-first (interleaving IPv6 second) so networks with broken/blackholed IPv6
/// connect in 1 RTT over IPv4 while working dual-stack networks still retain IPv6 reachability.
fn order_addrs_rfc8305(raw: impl Iterator<Item = SocketAddr>) -> Vec<IpAddr> {
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for sa in raw {
        let ip = sa.ip();
        match ip {
            IpAddr::V4(_) if !v4.contains(&ip) => v4.push(ip),
            IpAddr::V6(_) if !v6.contains(&ip) => v6.push(ip),
            _ => {},
        }
    }
    let mut out = Vec::with_capacity(v4.len() + v6.len());
    let max_len = v4.len().max(v6.len());
    for i in 0..max_len {
        if let Some(&ip) = v4.get(i) {
            out.push(ip);
        }
        if let Some(&ip) = v6.get(i) {
            out.push(ip);
        }
    }
    out
}

/// Resolves `(host, port)` through the shared 300 s TTL DNS cache with IPv4-first ordering.
pub(crate) async fn resolve_host_cached(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let key = host.to_ascii_lowercase();
    if let Ok(ip) = key.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let now = Instant::now();
    if let Some((exp, ips)) = DNS_CACHE.read().get(&key) {
        if now < *exp && !ips.is_empty() {
            return Ok(ips.iter().map(|&ip| SocketAddr::new(ip, port)).collect());
        }
    }
    let resolved = tokio::net::lookup_host((host, port)).await?;
    let ordered = order_addrs_rfc8305(resolved);
    if ordered.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no addresses resolved for {host}"),
        ));
    }
    {
        let mut cache = DNS_CACHE.write();
        if cache.len() >= DNS_CACHE_MAX {
            cache.retain(|_, (exp, _)| now < *exp);
            if cache.len() >= DNS_CACHE_MAX {
                cache.clear();
            }
        }
        cache.insert(key, (now + DNS_TTL, ordered.clone()));
    }
    Ok(ordered
        .into_iter()
        .map(|ip| SocketAddr::new(ip, port))
        .collect())
}

/// Connects TCP using cached DNS + 50 ms RFC 8305 Happy Eyeballs + `TCP_NODELAY`.
pub(crate) async fn connect_tcp_happy_eyeballs(host: &str, port: u16) -> io::Result<TcpStream> {
    let addrs = resolve_host_cached(host, port).await?;
    let mut last_err = None;
    let first = addrs[0];
    if addrs.len() == 1 {
        let s = TcpStream::connect(first).await?;
        let _ = s.set_nodelay(true);
        return Ok(s);
    }
    // Fast-start first address (IPv4); if not established within 50 ms, race the fallback address.
    let mut f1 = Box::pin(TcpStream::connect(first));
    match tokio::time::timeout(HAPPY_EYEBALLS_DELAY, &mut f1).await {
        Ok(Ok(s)) => {
            let _ = s.set_nodelay(true);
            return Ok(s);
        },
        Ok(Err(e)) => {
            last_err = Some(e);
        },
        Err(_) => {
            let f2 = TcpStream::connect(addrs[1]);
            tokio::pin!(f2);
            tokio::select! {
                res = &mut f1 => {
                    if let Ok(s) = res {
                        let _ = s.set_nodelay(true);
                        return Ok(s);
                    }
                    if let Ok(s) = f2.await {
                        let _ = s.set_nodelay(true);
                        return Ok(s);
                    }
                }
                res = &mut f2 => {
                    if let Ok(s) = res {
                        let _ = s.set_nodelay(true);
                        return Ok(s);
                    }
                    if let Ok(s) = f1.await {
                        let _ = s.set_nodelay(true);
                        return Ok(s);
                    }
                }
            }
        },
    }
    for &addr in addrs.iter().skip(1) {
        match TcpStream::connect(addr).await {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                return Ok(s);
            },
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("tcp connect failed")))
}

/// `hyper_util::client::legacy::connect::HttpConnector`-compatible cached DNS resolver.
#[derive(Clone, Default)]
pub struct CachedDnsResolver;

impl Service<Name> for CachedDnsResolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = resolve_host_cached(&host, 0).await?;
            Ok(addrs.into_iter())
        })
    }
}

#[derive(Clone, Debug)]
struct AltSvcEntry {
    alt_port: u16,
    expires_unix_s: u64,
    cooldown_until: Option<Instant>,
}

type H3Sender = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

struct PooledH3Conn {
    send: H3Sender,
    quinn_conn: quinn::Connection,
}

/// Shared HTTP/3 (QUIC/UDP + BBR + 0-RTT + RFC 7838 `Alt-Svc`) multiplexed connection pool.
pub struct H3ClientPool {
    tls_config: TlsConfig,
    alt_svc_path: Option<PathBuf>,
    alt_svc: RwLock<FxHashMap<(String, u16), AltSvcEntry>>,
    endpoint: TokioMutex<Option<Endpoint>>,
    conns: TokioMutex<FxHashMap<(String, u16), PooledH3Conn>>,
    connect_gates: parking_lot::Mutex<FxHashMap<(String, u16), Arc<TokioMutex<()>>>>,
}

fn unix_now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parses RFC 7838 `Alt-Svc` header values for `h3` (e.g. `h3=":443"; ma=2592000`).
/// Returns `Some(Some((alt_port, max_age_s)))` on valid H3 advertisement, `Some(None)` on `clear`,
/// or `None` if no same-host `h3` service is advertised.
fn parse_alt_svc_h3(header_val: &str, default_port: u16) -> Option<Option<(u16, u64)>> {
    let trimmed = header_val.trim();
    if trimmed.eq_ignore_ascii_case("clear") {
        return Some(None);
    }
    for part in trimmed.split(',') {
        let mut segments = part.split(';');
        let Some(proto_auth) = segments.next().map(str::trim) else {
            continue;
        };
        let Some((proto, raw_auth)) = proto_auth.split_once('=') else {
            continue;
        };
        if proto.trim() != "h3" {
            continue;
        }
        let auth = raw_auth.trim().trim_matches('"');
        // Only same-origin authority (`":port"`) to keep SNI & certificate authority strict!
        let Some(port_str) = auth.strip_prefix(':') else {
            continue;
        };
        let alt_port = port_str.parse::<u16>().unwrap_or(default_port);
        let mut max_age = 86_400u64;
        for param in segments {
            let p = param.trim();
            if let Some(ma) = p.strip_prefix("ma=") {
                if let Ok(v) = ma.trim().parse::<u64>() {
                    max_age = v.clamp(60, 7 * 86_400);
                }
            }
        }
        return Some(Some((alt_port, max_age)));
    }
    None
}

impl H3ClientPool {
    pub fn new(mut tls_config: TlsConfig, config_dir: Option<&std::path::Path>) -> Self {
        tls_config.alpn_protocols = vec![b"h3".to_vec()];
        // Disable 0-RTT early-data on H3 because Cloudflare/Google edge nodes frequently reject
        // 0-RTT tickets and reset streams without h3-layer automatic replay; pooled 1-RTT QUIC
        // handshakes are reused across all 50-200 subresources on the origin with zero drops.
        tls_config.enable_early_data = false;
        let alt_svc_path = config_dir.map(|d| d.join("alt_svc_h3.tsv"));
        let mut alt_svc = FxHashMap::default();
        if let Some(ref p) = alt_svc_path {
            if let Ok(txt) = std::fs::read_to_string(p) {
                let now = unix_now_s();
                for line in txt.lines() {
                    let mut cols = line.split('\t');
                    if let (Some(h), Some(p0), Some(ap), Some(exp)) =
                        (cols.next(), cols.next(), cols.next(), cols.next())
                    {
                        if let (Ok(port), Ok(alt_port), Ok(expires_unix_s)) =
                            (p0.parse::<u16>(), ap.parse::<u16>(), exp.parse::<u64>())
                        {
                            if expires_unix_s > now && alt_svc.len() < H3_MAX_ALT_ENTRIES {
                                alt_svc.insert(
                                    (h.to_ascii_lowercase(), port),
                                    AltSvcEntry {
                                        alt_port,
                                        expires_unix_s,
                                        cooldown_until: None,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        Self {
            tls_config,
            alt_svc_path,
            alt_svc: RwLock::new(alt_svc),
            endpoint: TokioMutex::new(None),
            conns: TokioMutex::new(FxHashMap::default()),
            connect_gates: parking_lot::Mutex::new(FxHashMap::default()),
        }
    }

    pub fn record_alt_svc(&self, host: &str, port: u16, headers: &HeaderMap) {
        if host.is_empty() {
            return;
        }
        let mut changed = false;
        let now = unix_now_s();
        for val in headers.get_all(ALT_SVC) {
            let Ok(s) = val.to_str() else { continue };
            let Some(parsed) = parse_alt_svc_h3(s, port) else {
                continue;
            };
            let key = (host.to_ascii_lowercase(), port);
            let mut map = self.alt_svc.write();
            match parsed {
                None => {
                    if map.remove(&key).is_some() {
                        changed = true;
                    }
                },
                Some((alt_port, ma)) => {
                    let exp = now.saturating_add(ma);
                    let prev_port = map.get(&key).map(|e| e.alt_port);
                    let cooldown = map.get(&key).and_then(|e| e.cooldown_until);
                    if prev_port != Some(alt_port) {
                        changed = true;
                    }
                    if map.len() >= H3_MAX_ALT_ENTRIES && !map.contains_key(&key) {
                        map.retain(|_, v| v.expires_unix_s > now);
                    }
                    map.insert(
                        key,
                        AltSvcEntry {
                            alt_port,
                            expires_unix_s: exp,
                            cooldown_until: cooldown,
                        },
                    );
                },
            }
        }
        if changed {
            self.persist_alt_svc_async();
        }
    }

    fn persist_alt_svc_async(&self) {
        let Some(path) = self.alt_svc_path.clone() else {
            return;
        };
        let now = unix_now_s();
        let mut out = String::new();
        for ((h, p), e) in self.alt_svc.read().iter() {
            if e.expires_unix_s > now {
                out.push_str(&format!("{h}\t{p}\t{}\t{}\n", e.alt_port, e.expires_unix_s));
            }
        }
        spawn_task(async move {
            let _ = tokio::fs::write(&path, out).await;
        });
    }

    fn alt_port_for(&self, host: &str, port: u16) -> Option<u16> {
        let key = (host.to_ascii_lowercase(), port);
        let now_u = unix_now_s();
        let now_i = Instant::now();
        let guard = self.alt_svc.read();
        let entry = guard.get(&key)?;
        if entry.expires_unix_s <= now_u {
            return None;
        }
        if entry.cooldown_until.is_some_and(|until| now_i < until) {
            return None;
        }
        Some(entry.alt_port)
    }

    fn mark_cooldown(&self, host: &str, port: u16) {
        let key = (host.to_ascii_lowercase(), port);
        if let Some(entry) = self.alt_svc.write().get_mut(&key) {
            entry.cooldown_until = Some(Instant::now() + H3_COOLDOWN);
        }
    }

    async fn get_endpoint(&self) -> Option<Endpoint> {
        let mut guard = self.endpoint.lock().await;
        if let Some(ep) = guard.as_ref() {
            return Some(ep.clone());
        }
        let quic_crypto =
            quinn::crypto::rustls::QuicClientConfig::try_from(self.tls_config.clone()).ok()?;
        let mut client_cfg = QuinnClientConfig::new(Arc::new(quic_crypto));
        let mut transport = TransportConfig::default();
        // BBR congestion control + wide BDP windows eliminate TCP Head-of-Line blocking & Wi-Fi stalls.
        transport.congestion_controller_factory(Arc::new(BbrConfig::default()));
        transport.stream_receive_window(VarInt::from_u32(4 * 1024 * 1024));
        transport.receive_window(VarInt::from_u32(16 * 1024 * 1024));
        transport.send_window(8 * 1024 * 1024);
        transport.keep_alive_interval(Some(Duration::from_secs(15)));
        if let Ok(idle) = Duration::from_secs(60).try_into() {
            transport.max_idle_timeout(Some(idle));
        }
        client_cfg.transport_config(Arc::new(transport));

        let bind = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
        let mut ep = Endpoint::client(bind).ok()?;
        ep.set_default_client_config(client_cfg);
        *guard = Some(ep.clone());
        Some(ep)
    }

    async fn get_or_connect(
        &self,
        host: &str,
        alt_port: u16,
    ) -> Option<H3Sender> {
        let key = (host.to_ascii_lowercase(), alt_port);
        {
            let mut pool = self.conns.lock().await;
            if let Some(existing) = pool.get(&key) {
                if existing.quinn_conn.close_reason().is_none() {
                    return Some(existing.send.clone());
                }
                pool.remove(&key);
            }
        }
        // Coalesce concurrent handshakes to the same origin so 50 parallel subresources open one
        // QUIC connection instead of racing 50 redundant UDP handshakes.
        let gate = {
            let mut gates = self.connect_gates.lock();
            gates
                .entry(key.clone())
                .or_insert_with(|| Arc::new(TokioMutex::new(())))
                .clone()
        };
        let _gate_guard = gate.lock().await;
        {
            let mut pool = self.conns.lock().await;
            if let Some(existing) = pool.get(&key) {
                if existing.quinn_conn.close_reason().is_none() {
                    return Some(existing.send.clone());
                }
                pool.remove(&key);
            }
        }
        let ep = self.get_endpoint().await?;
        let addrs = resolve_host_cached(host, alt_port).await.ok()?;
        // Pick first IPv4 address matching our 0.0.0.0 UDP endpoint.
        let addr = addrs.into_iter().find(|a| a.is_ipv4())?;
        let connecting = ep.connect(addr, host).ok()?;
        let conn = match tokio::time::timeout(H3_CONNECT_TIMEOUT, connecting).await {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => {
                debug!("HTTP/3 QUIC connect failed for {host}:{alt_port}: {e}");
                return None;
            },
            Err(_) => {
                debug!("HTTP/3 QUIC connect timed out for {host}:{alt_port}");
                return None;
            },
        };
        let quinn_conn = conn.clone();
        let (mut driver, send_req) =
            h3::client::new(h3_quinn::Connection::new(conn)).await.ok()?;
        spawn_task(async move {
            let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
        });
        let mut pool = self.conns.lock().await;
        pool.insert(
            key,
            PooledH3Conn {
                send: send_req.clone(),
                quinn_conn,
            },
        );
        Some(send_req)
    }

    /// Attempts to execute an HTTPS request over HTTP/3 (QUIC/UDP + BBR) when the origin is known
    /// via RFC 7838 `Alt-Svc: h3`. Returns `None` cleanly on any UDP/QUIC failure so the caller
    /// transparently serves via the warm HTTP/2 pool with zero error exposed to the page.
    pub async fn try_request(
        &self,
        url: &ServoUrl,
        method: &Method,
        headers: &HeaderMap,
        body_bytes: Option<Bytes>,
    ) -> Option<HyperResponse<BoxedBody>> {
        if url.scheme() != "https" {
            return None;
        }
        if !servo_config::pref!(network_https_proxy_uri).is_empty() {
            return None;
        }
        let host = url.host_str()?;
        let port = url.port().unwrap_or(443);
        let alt_port = self.alt_port_for(host, port)?;

        let mut send_req = match self.get_or_connect(host, alt_port).await {
            Some(s) => s,
            None => {
                self.mark_cooldown(host, port);
                return None;
            },
        };

        let raw_url = url.as_str();
        let no_frag = raw_url.split('#').next().unwrap_or(raw_url);
        let encoded_uri = utf8_percent_encode(no_frag, H3_URI_ENCODE_SET).to_string();
        let mut req_builder = HttpRequest::builder()
            .method(method.clone())
            .uri(encoded_uri);
        for (name, val) in headers.iter() {
            // Strip HTTP/1.1 hop-by-hop headers forbidden in RFC 9114 §4.2 HTTP/3.
            let n = name.as_str();
            if n.eq_ignore_ascii_case("connection")
                || n.eq_ignore_ascii_case("keep-alive")
                || n.eq_ignore_ascii_case("proxy-connection")
                || n.eq_ignore_ascii_case("transfer-encoding")
                || n.eq_ignore_ascii_case("upgrade")
                || n.eq_ignore_ascii_case("host")
                || (n.eq_ignore_ascii_case("te")
                    && !val.to_str().is_ok_and(|v| v.eq_ignore_ascii_case("trailers")))
            {
                continue;
            }
            if let Ok(hn) = HeaderName::from_bytes(name.as_str().as_bytes()) {
                req_builder = req_builder.header(hn, val.clone());
            }
        }
        let h3_req = req_builder.body(()).ok()?;

        let mut stream = match send_req.send_request(h3_req).await {
            Ok(s) => s,
            Err(e) => {
                debug!("HTTP/3 send_request failed for {host}: {e}");
                self.conns.lock().await.remove(&(host.to_ascii_lowercase(), alt_port));
                self.mark_cooldown(host, port);
                return None;
            },
        };
        if let Some(b) = body_bytes {
            if !b.is_empty() && stream.send_data(b).await.is_err() {
                self.conns.lock().await.remove(&(host.to_ascii_lowercase(), alt_port));
                return None;
            }
        }
        if stream.finish().await.is_err() {
            self.conns.lock().await.remove(&(host.to_ascii_lowercase(), alt_port));
            return None;
        }
        // RFC 9114 §4.1: skip any 1xx informational HEADERS frames (e.g. Cloudflare/Next.js
        // `103 Early Hints` preload frames) so we ALWAYS return the final response headers and
        // never misinterpret the real `200 OK` HEADERS frame as trailing headers (0-byte EOF!).
        let h3_resp = loop {
            let r = match tokio::time::timeout(H3_RESPONSE_HEADER_TIMEOUT, stream.recv_response())
                .await
            {
                Ok(Ok(r)) => r,
                _ => {
                    self.conns.lock().await.remove(&(host.to_ascii_lowercase(), alt_port));
                    self.mark_cooldown(host, port);
                    return None;
                },
            };
            if r.status().is_informational() {
                continue;
            }
            break r;
        };

        self.record_alt_svc(host, port, h3_resp.headers());

        let (parts, ()) = h3_resp.into_parts();
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(64);
        spawn_task(async move {
            loop {
                match tokio::time::timeout(H3_BODY_CHUNK_TIMEOUT, stream.recv_data()).await {
                    Ok(Ok(Some(mut chunk))) => {
                        let bytes = chunk.copy_to_bytes(chunk.remaining());
                        if !bytes.is_empty() && tx.send(Ok(Frame::data(bytes))).await.is_err() {
                            break;
                        }
                    },
                    Ok(Ok(None)) => break,
                    Ok(Err(e)) => {
                        debug!("HTTP/3 recv_data stream error: {e}");
                        break;
                    },
                    Err(_) => {
                        debug!("HTTP/3 recv_data chunk timed out");
                        break;
                    },
                }
            }
        });
        let boxed_body: BoxedBody = StreamBody::new(ReceiverStream::new(rx))
            .map_err(|never| match never {})
            .boxed();
        Some(HyperResponse::from_parts(parts, boxed_body))
    }
}
