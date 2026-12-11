//! Receiving pages from the phone: ntfy signalling + WebRTC data channel.
//! Protocol: see the comment at the top of the script in docs/index.html.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use futures_util::StreamExt;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbImage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use webrtc::data_channel::{DataChannel, DataChannelEvent};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder, RTCIceGatheringState,
    RTCIceServer, RTCPeerConnectionState, RTCSessionDescription,
};

use crate::crypto::{SecretBox, b64u};

const MAX_PAGE: usize = 60 * 1024 * 1024;
const MAX_SIGNAL_AGE_MS: f64 = 120_000.0;

pub enum NetEvent {
    Status(String),
    Page { seq: u32, path: PathBuf, prepared: crate::scan::Prepared },
    Deleted { seq: u32 },
    PhoneDone,
    /// The phone runs a different page version than this build expects.
    PageMismatch { phone: Option<u64> },
}

/// Version of the desktop <-> phone page protocol. Bump together with PROTOCOL in
/// docs/index.html whenever the desktop needs a newer page.
pub const PROTOCOL: u64 = 2;

pub type Sink = Arc<dyn Fn(NetEvent) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

pub struct Session {
    pub id: String,
    pub key: [u8; 32],
    pub relay: String,
    pub folder: PathBuf,
    pub ice_servers: Vec<IceServer>,
}

impl Session {
    pub fn new(relay: &str, folder: PathBuf, ice_servers: Vec<IceServer>) -> Self {
        Self {
            id: b64u(&rand::random::<[u8; 16]>()),
            key: rand::random(),
            relay: relay.trim_end_matches('/').to_string(),
            folder,
            ice_servers,
        }
    }

    pub fn phone_url(&self, page_url: &str) -> String {
        let mut url = format!("{page_url}#s={}&k={}", self.id, b64u(&self.key));
        if self.relay != crate::DEFAULT_RELAY {
            url += &format!("&r={}", self.relay);
        }
        url
    }
}

/// Decode an image file's bytes, applying the EXIF orientation.
pub fn decode(bytes: &[u8]) -> Result<RgbImage> {
    let mut decoder = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut img = DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok(img.to_rgb8())
}

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as f64
}

/// Pages received in this session, shared by all connections (the phone may reconnect).
struct Store {
    folder: PathBuf,
    ids: HashMap<(String, u64), u32>,
    files: HashMap<u32, PathBuf>,
}

impl Store {
    fn seq_for(&mut self, inst: &str, i: u64) -> u32 {
        let next = self.ids.len() as u32 + 1;
        *self.ids.entry((inst.to_string(), i)).or_insert(next)
    }
}

pub async fn run(session: Session, sink: Sink) -> Result<()> {
    let http = reqwest::Client::builder().read_timeout(Duration::from_secs(90)).build()?;
    let sbox = Arc::new(SecretBox::new(&session.key));
    let to_desktop = format!("{}/{}-d", session.relay, session.id);
    let to_phone = format!("{}/{}-p", session.relay, session.id);

    // Connection settings for the phone; ntfy caches it, so the phone gets it whenever it subscribes.
    let ice_json: Vec<Value> = session
        .ice_servers
        .iter()
        .map(|s| {
            let mut v = json!({"urls": s.urls});
            if let Some(u) = &s.username {
                v["username"] = json!(u);
            }
            if let Some(c) = &s.credential {
                v["credential"] = json!(c);
            }
            v
        })
        .collect();
    let config = sbox.seal(&json!({"type": "config", "iceServers": ice_json, "t": now_ms(), "protocol": PROTOCOL}), "to-phone");
    loop {
        match http.post(&to_phone).body(config.clone()).send().await.and_then(|r| r.error_for_status()) {
            Ok(_) => break,
            Err(e) => {
                sink(NetEvent::Status(format!("relay unreachable ({e}), retrying…")));
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
    sink(NetEvent::Status("waiting for phone".into()));

    let (tx, mut rx) = mpsc::channel::<String>(16);
    tokio::spawn(subscribe(http.clone(), to_desktop, tx));

    let store = Arc::new(Mutex::new(Store { folder: session.folder.clone(), ids: HashMap::new(), files: HashMap::new() }));
    let mut answered: HashSet<String> = HashSet::new();
    let mut current: Option<Arc<dyn PeerConnection>> = None;

    while let Some(text) = rx.recv().await {
        let Ok(msg) = sbox.unseal(&text, "to-desktop") else { continue };
        if msg["type"] != "offer" {
            continue;
        }
        let (Some(cid), Some(sdp), Some(t)) = (msg["cid"].as_str(), msg["sdp"].as_str(), msg["t"].as_f64()) else { continue };
        if (now_ms() - t).abs() > MAX_SIGNAL_AGE_MS || !answered.insert(cid.to_string()) {
            continue;
        }
        let phone = msg["protocol"].as_u64();
        if phone != Some(PROTOCOL) {
            sink(NetEvent::PageMismatch { phone });
        }
        if let Some(old) = current.take() {
            let _ = old.close().await;
        }
        match answer(&session, sdp, store.clone(), sink.clone()).await {
            Ok((pc, answer_sdp)) => {
                current = Some(pc);
                let body = sbox.seal(&json!({"type": "answer", "cid": cid, "sdp": answer_sdp}), "to-phone");
                if let Err(e) = http.post(&to_phone).body(body).send().await {
                    sink(NetEvent::Status(format!("could not answer phone: {e}")));
                }
            }
            Err(e) => sink(NetEvent::Status(format!("could not answer phone: {e:#}"))),
        }
    }
    Ok(())
}

/// Stream messages from an ntfy topic forever, reconnecting on errors.
async fn subscribe(http: reqwest::Client, url: String, tx: mpsc::Sender<String>) {
    let mut since = format!("{}", (now_ms() / 1000.0) as u64 - 5);
    loop {
        if let Ok(resp) = http.get(format!("{url}/json?since={since}")).send().await {
            let mut stream = resp.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            while let Some(Ok(chunk)) = stream.next().await {
                buf.extend_from_slice(&chunk);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    let Ok(v) = serde_json::from_slice::<Value>(&line) else { continue };
                    if v["event"] == "message" {
                        if let Some(id) = v["id"].as_str() {
                            since = id.to_string();
                        }
                        if let Some(m) = v["message"].as_str() {
                            if tx.send(m.to_string()).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

struct Handler {
    gathered: mpsc::Sender<()>,
    store: Arc<Mutex<Store>>,
    sink: Sink,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            let _ = self.gathered.try_send(());
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        match state {
            RTCPeerConnectionState::Connected => (self.sink)(NetEvent::Status("phone connected".into())),
            RTCPeerConnectionState::Failed => (self.sink)(NetEvent::Status("connection failed – phone will retry".into())),
            RTCPeerConnectionState::Disconnected => (self.sink)(NetEvent::Status("phone disconnected".into())),
            _ => {}
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let (store, sink) = (self.store.clone(), self.sink.clone());
        tokio::spawn(async move {
            if let Err(e) = channel_loop(dc, store, sink.clone()).await {
                sink(NetEvent::Status(format!("data channel error: {e:#}")));
            }
        });
    }
}

async fn answer(session: &Session, offer_sdp: &str, store: Arc<Mutex<Store>>, sink: Sink) -> Result<(Arc<dyn PeerConnection>, String)> {
    let (gtx, mut grx) = mpsc::channel(1);
    let config = RTCConfigurationBuilder::new()
        .with_ice_servers(
            session
                .ice_servers
                .iter()
                .map(|s| RTCIceServer {
                    urls: s.urls.clone(),
                    username: s.username.clone().unwrap_or_default(),
                    credential: s.credential.clone().unwrap_or_default(),
                })
                .collect(),
        )
        .build();
    let pc: Arc<dyn PeerConnection> = Arc::new(
        PeerConnectionBuilder::new()
            .with_configuration(config)
            .with_handler(Arc::new(Handler { gathered: gtx, store, sink }))
            .with_udp_addrs(vec!["0.0.0.0:0"])
            .build()
            .await?,
    );
    pc.set_remote_description(RTCSessionDescription::offer(offer_sdp.to_string())?).await?;
    let answer = pc.create_answer(None).await?;
    pc.set_local_description(answer).await?;
    let _ = tokio::time::timeout(Duration::from_secs(5), grx.recv()).await;
    let local = pc.local_description().await.ok_or_else(|| anyhow!("no local description"))?;
    Ok((pc, local.sdp))
}

struct Incoming {
    capture: String,
    inst: String,
    i: u64,
    size: usize,
    buf: Vec<u8>,
}

async fn channel_loop(dc: Arc<dyn DataChannel>, store: Arc<Mutex<Store>>, sink: Sink) -> Result<()> {
    let mut cur: Option<Incoming> = None;
    while let Some(ev) = dc.poll().await {
        let msg = match ev {
            DataChannelEvent::OnMessage(m) => m,
            DataChannelEvent::OnClose => break,
            _ => continue,
        };
        if !msg.is_string {
            if let Some(c) = cur.as_mut() {
                c.buf.extend_from_slice(&msg.data);
                if c.buf.len() > MAX_PAGE {
                    let i = c.i;
                    cur = None;
                    reply(&dc, json!({"type": "nack", "i": i, "error": "too large"})).await?;
                }
            }
            continue;
        }
        let m: Value = serde_json::from_slice(&msg.data).context("bad control message")?;
        match m["type"].as_str() {
            Some("page") => {
                cur = Some(Incoming {
                    capture: m["capture"].as_str().unwrap_or("unknown").to_string(),
                    inst: m["inst"].as_str().unwrap_or_default().to_string(),
                    i: m["i"].as_u64().unwrap_or(0),
                    size: m["size"].as_u64().unwrap_or(0) as usize,
                    buf: Vec::new(),
                });
            }
            Some("end") => {
                let Some(c) = cur.take() else { continue };
                if c.buf.len() != c.size {
                    reply(&dc, json!({"type": "nack", "i": c.i, "error": "incomplete"})).await?;
                    continue;
                }
                let (seq, path) = {
                    let mut s = store.lock().unwrap();
                    let seq = s.seq_for(&c.inst, c.i);
                    (seq, s.folder.join(format!("page-{seq:04}.jpg")))
                };
                let bytes = c.buf;
                let decoded = tokio::task::spawn_blocking(move || -> Result<(crate::scan::Prepared, Vec<u8>)> {
                    let img = decode(&bytes)?;
                    Ok((crate::scan::prepare(&img), bytes))
                })
                .await?;
                match decoded {
                    Ok((prepared, bytes)) => {
                        std::fs::write(&path, &bytes).with_context(|| format!("writing {}", path.display()))?;
                        store.lock().unwrap().files.insert(seq, path.clone());
                        log_capture(&path, seq, &c.capture);
                        sink(NetEvent::Page { seq, path, prepared });
                        sink(NetEvent::Status(format!("page {seq}: {}", c.capture)));
                        reply(&dc, json!({"type": "ack", "i": c.i})).await?;
                    }
                    Err(e) => {
                        sink(NetEvent::Status(format!("page {seq}: not a readable image")));
                        reply(&dc, json!({"type": "nack", "i": c.i, "error": format!("not an image: {e}")})).await?;
                    }
                }
            }
            Some("delete") => {
                let key = (m["inst"].as_str().unwrap_or_default().to_string(), m["i"].as_u64().unwrap_or(0));
                let removed = {
                    let mut s = store.lock().unwrap();
                    s.ids.get(&key).copied().and_then(|seq| s.files.remove(&seq).map(|p| (seq, p)))
                };
                if let Some((seq, path)) = removed {
                    let _ = std::fs::remove_file(path);
                    sink(NetEvent::Deleted { seq });
                }
                reply(&dc, json!({"type": "ack", "i": m["i"]})).await?;
            }
            Some("done") => {
                reply(&dc, json!({"type": "bye"})).await?;
                sink(NetEvent::PhoneDone);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Append the phone's capture details to `capture.log` in the session folder.
fn log_capture(page: &std::path::Path, seq: u32, capture: &str) {
    use std::io::Write;
    let Some(dir) = page.parent() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("capture.log")) {
        let _ = writeln!(f, "{} page {seq}: {capture}", chrono::Local::now().format("%H:%M:%S"));
    }
}

async fn reply(dc: &Arc<dyn DataChannel>, v: Value) -> Result<()> {
    dc.send_text(&v.to_string()).await.map_err(|e| anyhow!("send: {e}"))
}

