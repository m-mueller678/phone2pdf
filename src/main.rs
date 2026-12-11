//! phonescan: photograph pages with your phone, crop and clean them up on the desktop, export a PDF.

mod app;
mod crypto;
mod detect;
mod geom;
mod net;
mod pdf;
mod process;
mod scan;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, bail};
use clap::Parser;
use serde_json::Value;

use crate::process::Preset;

pub const DEFAULT_PAGE_URL: &str = "https://m-mueller678.github.io/phone2pdf/";
pub const DEFAULT_RELAY: &str = "https://ntfy.sh";
const STUN: &str = "stun:stun.l.google.com:19302";

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Photos to open directly, without connecting a phone.
    files: Vec<PathBuf>,

    /// Where the phone page (docs/index.html) is hosted.
    #[arg(long, env = "PHONESCAN_PAGE_URL", default_value = DEFAULT_PAGE_URL)]
    page_url: String,

    /// ntfy server used to exchange the (encrypted) connection details.
    #[arg(long, default_value = DEFAULT_RELAY)]
    relay: String,

    /// JSON file with STUN/TURN servers: [{"urls": "turn:…", "username": "…", "credential": "…"}].
    #[arg(long, env = "PHONESCAN_ICE_SERVERS")]
    ice_servers: Option<PathBuf>,

    /// Where received photos and exported PDFs go (a sub-folder per session) [default: ./scans].
    #[arg(long)]
    dir: Option<PathBuf>,

    /// Initial post-processing preset: original, color, gray or bw.
    #[arg(long, default_value = "color", value_parser = parse_preset)]
    preset: Preset,

    /// Receive photos without a window; exit when the phone taps Done.
    #[arg(long)]
    headless: bool,

    /// Print the phone URL (it contains the session key).
    #[arg(long)]
    print_url: bool,

    /// With FILES: auto-crop them and write this PDF without opening a window.
    #[arg(long, value_name = "PDF")]
    export: Option<PathBuf>,
}

fn parse_preset(s: &str) -> Result<Preset, String> {
    Preset::from_name(s).ok_or_else(|| format!("unknown preset {s:?} (original, color, gray, bw)"))
}

fn ice_servers(path: Option<&PathBuf>) -> Result<Vec<net::IceServer>> {
    let Some(path) = path else {
        return Ok(vec![net::IceServer { urls: vec![STUN.into()], username: None, credential: None }]);
    };
    let v: Value = serde_json::from_str(&std::fs::read_to_string(path)?).context("parsing ICE server file")?;
    let Some(list) = v.as_array() else { bail!("ICE server file must contain a JSON array") };
    list.iter()
        .map(|s| {
            let urls = match &s["urls"] {
                Value::String(u) => vec![u.clone()],
                Value::Array(a) => a.iter().filter_map(|u| u.as_str().map(String::from)).collect(),
                _ => bail!("each ICE server needs \"urls\""),
            };
            Ok(net::IceServer {
                urls,
                username: s["username"].as_str().map(String::from),
                credential: s["credential"].as_str().map(String::from),
            })
        })
        .collect()
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Some(out) = &cli.export {
        return export_files(&cli.files, out, cli.preset);
    }

    let receive = cli.files.is_empty();
    let base = cli.dir.clone().unwrap_or_else(|| PathBuf::from("scans"));
    let session = if receive {
        let folder = base.join(chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string());
        std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
        Some(net::Session::new(&cli.relay, folder, ice_servers(cli.ice_servers.as_ref())?))
    } else {
        None
    };
    let phone_url = session.as_ref().map(|s| s.phone_url(&cli.page_url));
    if let (true, Some(url)) = (cli.print_url, &phone_url) {
        println!("{url}");
    }

    if cli.headless {
        let Some(session) = session else { bail!("--headless receives from a phone; it can't be combined with FILES") };
        return headless(session);
    }

    let export_dir = match &session {
        Some(s) => s.folder.clone(),
        None => cli.files[0].canonicalize()?.parent().map(PathBuf::from).unwrap_or_default(),
    };
    let files = cli.files.clone();
    let preset = cli.preset;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default().with_inner_size([1280.0, 860.0]).with_title("phonescan"),
        ..Default::default()
    };
    eframe::run_native(
        "phonescan",
        options,
        Box::new(move |cc| {
            let (tx, rx) = mpsc::channel();
            let ctx = cc.egui_ctx.clone();
            if let Some(session) = session {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                let sink: net::Sink = Arc::new(move |ev| {
                    let _ = tx.send(app::Incoming::Net(ev));
                    ctx.request_repaint();
                });
                std::thread::spawn(move || {
                    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
                    if let Err(e) = rt.block_on(net::run(session, sink.clone())) {
                        sink(net::NetEvent::Status(format!("network stopped: {e:#}")));
                    }
                });
            }
            let pending = files.len();
            if !files.is_empty() {
                app::App::load_files(tx.clone(), ctx, files);
            }
            Ok(Box::new(app::App::new(cc, app::Options { phone_url, export_dir, preset, rx, tx }, pending)))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Receive without a GUI (used by tests/e2e.py): print progress, exit after "Done".
fn headless(session: net::Session) -> Result<()> {
    println!("Photos are saved to {}", session.folder.display());
    let count = Arc::new(Mutex::new(0usize));
    let sink: net::Sink = Arc::new(move |ev| match ev {
        net::NetEvent::Status(s) => println!("  {s}"),
        net::NetEvent::Page { seq, prepared, .. } => {
            let mut n = count.lock().unwrap();
            *n += 1;
            let [w, h] = prepared.full_size;
            println!("  received page {seq} ({w}x{h}) – {n} total");
        }
        net::NetEvent::Deleted { seq } => {
            let mut n = count.lock().unwrap();
            *n -= 1;
            println!("  page {seq} deleted – {n} total");
        }
        net::NetEvent::PageMismatch { phone } => {
            println!("  WARNING: {}", app::mismatch_text(phone));
        }
        net::NetEvent::PhoneDone => {
            println!("  phone finished");
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(500));
                std::process::exit(0);
            });
        }
    });
    tokio::runtime::Runtime::new()?.block_on(net::run(session, sink))
}

/// Non-interactive: auto-crop each file and export one PDF.
fn export_files(files: &[PathBuf], out: &PathBuf, preset: Preset) -> Result<()> {
    if files.is_empty() {
        bail!("--export needs at least one photo");
    }
    let mut items = Vec::new();
    for f in files {
        let p = scan::load_file(f)?;
        match p.auto_quad {
            Some(q) => println!("{}: page found at {}", f.display(), fmt_quad(&q)),
            None => println!("{}: no page found, using the whole photo", f.display()),
        }
        items.push(scan::ExportItem { path: f.clone(), quad: p.auto_quad.unwrap_or(geom::FULL), preset });
    }
    scan::export_pdf(&items, out, |_| {})?;
    println!("wrote {}", out.display());
    Ok(())
}

fn fmt_quad(q: &geom::Quad) -> String {
    q.iter().map(|[x, y]| format!("({x:.3}, {y:.3})")).collect::<Vec<_>>().join(" ")
}
