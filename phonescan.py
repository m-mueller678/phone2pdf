"""phonescan: photograph pages with your phone, fix them with Perspec, assemble them in NAPS2.

1. Prints a QR code linking to the phone page (a static site, e.g. GitHub Pages).
2. The phone connects directly to this program over WebRTC; the ntfy relay is only
   used to exchange the (encrypted) connection details.
3. Each photo is sent as soon as it is taken and saved to ~/scans/<date_time>/.
4. When the phone taps "Done" (or you press Ctrl-C), Perspec opens every page so you
   can confirm the detected corners (Enter = accept).
5. The corrected pages are bundled and opened in NAPS2 for reordering, OCR and export.
"""

import argparse
import asyncio
import base64
import io
import json
import logging
import os
import secrets
import subprocess
import sys
import threading
import time
import urllib.request
import zlib
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

from aiortc import RTCConfiguration, RTCIceServer, RTCPeerConnection, RTCSessionDescription
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from PIL import Image, ImageOps

# Where the phone page (docs/index.html) is hosted. Override with --page-url or $PHONESCAN_PAGE_URL.
DEFAULT_PAGE_URL = "https://m-mueller678.github.io/phone2pdf/"
DEFAULT_RELAY = "https://ntfy.sh"
STUN = "stun:stun.l.google.com:19302"
MAX_PAGE = 60 * 1024 * 1024
MAX_SIGNAL_AGE_MS = 2 * 60 * 1000


def b64u_enc(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def b64u_dec(s: str) -> bytes:
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


class Box:
    """AES-GCM + raw deflate, matching seal()/unseal() in docs/index.html."""

    def __init__(self, key: bytes):
        self.aead = AESGCM(key)

    def seal(self, obj: dict, aad: str) -> str:
        c = zlib.compressobj(wbits=-15)
        packed = c.compress(json.dumps(obj).encode()) + c.flush()
        iv = os.urandom(12)
        return b64u_enc(iv + self.aead.encrypt(iv, packed, aad.encode()))

    def unseal(self, text: str, aad: str) -> dict:
        raw = b64u_dec(text.strip())
        packed = self.aead.decrypt(raw[:12], raw[12:], aad.encode())
        return json.loads(zlib.decompress(packed, wbits=-15))


@dataclass
class Session:
    folder: Path
    relay: str
    session_id: str = field(default_factory=lambda: secrets.token_urlsafe(16))
    key: bytes = field(default_factory=lambda: os.urandom(32))
    ice_servers: list[dict] = field(default_factory=lambda: [{"urls": [STUN]}])
    pages: dict[int, Path] = field(default_factory=dict)   # seq -> file
    ids: dict[tuple[str, int], int] = field(default_factory=dict)  # (phone instance, index) -> seq

    def seq_for(self, inst: str, i: int) -> int:
        return self.ids.setdefault((inst, i), len(self.ids) + 1)


# ---------------------------------------------------------------- relay (ntfy)

def subscribe_thread(url: str, since: int, deliver) -> None:
    """Stream messages from an ntfy topic forever, reconnecting on errors."""
    seen: set[str] = set()
    while True:
        try:
            with urllib.request.urlopen(f"{url}/json?since={since}", timeout=90) as r:
                for line in r:
                    m = json.loads(line)
                    if m.get("event") == "message" and m["id"] not in seen:
                        seen.add(m["id"])
                        since = max(since, int(m["time"]))
                        deliver(m["message"])
        except Exception as e:  # noqa: BLE001 - network hiccups; retry
            logging.debug("relay subscription: %s", e)
            time.sleep(2)


def publish(url: str, body: str) -> None:
    req = urllib.request.Request(url, data=body.encode(), method="POST")
    with urllib.request.urlopen(req, timeout=20) as r:
        r.read()


# ---------------------------------------------------------------- page receiving

def save_image(data: bytes, out: Path) -> tuple[int, int]:
    img = Image.open(io.BytesIO(data))
    img = ImageOps.exif_transpose(img).convert("RGB")  # bake in the phone's rotation
    img.save(out, "JPEG", quality=93)
    return img.size


class Receiver:
    def __init__(self, session: Session, channel, done: asyncio.Event):
        self.session, self.channel, self.done = session, channel, done
        self.cur: dict | None = None
        channel.on("message", self.on_message)

    def send(self, obj: dict) -> None:
        if self.channel.readyState == "open":
            self.channel.send(json.dumps(obj))

    def on_message(self, msg) -> None:
        if isinstance(msg, bytes):
            if self.cur is not None:
                self.cur["buf"] += msg
                if len(self.cur["buf"]) > MAX_PAGE:
                    self.send({"type": "nack", "i": self.cur["i"], "error": "too large"})
                    self.cur = None
            return
        m = json.loads(msg)
        if m["type"] == "page":
            self.cur = {"inst": str(m["inst"]), "i": int(m["i"]), "size": int(m["size"]), "buf": bytearray()}
        elif m["type"] == "end" and self.cur is not None:
            cur, self.cur = self.cur, None
            asyncio.ensure_future(self.finish(cur))
        elif m["type"] == "delete":
            seq = self.session.ids.get((str(m["inst"]), int(m["i"])))
            path = self.session.pages.pop(seq, None)
            if path is not None:
                path.unlink(missing_ok=True)
                print(f"  page {seq} deleted – {len(self.session.pages)} total", flush=True)
            self.send({"type": "ack", "i": m["i"]})
        elif m["type"] == "done":
            self.send({"type": "bye"})
            self.done.set()

    async def finish(self, cur: dict) -> None:
        if len(cur["buf"]) != cur["size"]:
            return self.send({"type": "nack", "i": cur["i"], "error": "incomplete"})
        seq = self.session.seq_for(cur["inst"], cur["i"])
        out = self.session.folder / f"page-{seq:04d}.jpg"
        try:
            w, h = await asyncio.to_thread(save_image, bytes(cur["buf"]), out)
        except Exception as e:  # noqa: BLE001 - report decode failures to the phone
            print(f"  page {seq}: not a readable image ({e})", flush=True)
            return self.send({"type": "nack", "i": cur["i"], "error": f"not an image: {e}"})
        self.session.pages[seq] = out
        print(f"  received page {seq} ({w}x{h}) – {len(self.session.pages)} total", flush=True)
        self.send({"type": "ack", "i": cur["i"]})


# ---------------------------------------------------------------- signalling + WebRTC

async def serve(session: Session, done: asyncio.Event) -> None:
    loop = asyncio.get_running_loop()
    box = Box(session.key)
    inbox: asyncio.Queue[str] = asyncio.Queue()
    to_desktop = f"{session.relay}/{session.session_id}-d"
    to_phone = f"{session.relay}/{session.session_id}-p"
    threading.Thread(
        target=subscribe_thread,
        args=(to_desktop, int(time.time()) - 5, lambda t: loop.call_soon_threadsafe(inbox.put_nowait, t)),
        daemon=True,
    ).start()

    ice = session.ice_servers
    config = RTCConfiguration(iceServers=[
        RTCIceServer(urls=x["urls"], username=x.get("username"), credential=x.get("credential")) for x in ice
    ])
    # Cached by ntfy, so the phone receives it whenever it subscribes.
    await asyncio.to_thread(publish, to_phone, box.seal({"type": "config", "iceServers": ice, "t": int(time.time() * 1000)}, "to-phone"))
    current: RTCPeerConnection | None = None
    answered: set[str] = set()

    async def handle(text: str) -> None:
        nonlocal current
        try:
            m = box.unseal(text, "to-desktop")
        except Exception:  # noqa: BLE001 - wrong key / tampered / foreign message
            return
        if m.get("type") != "offer" or m["cid"] in answered:
            return
        if abs(time.time() * 1000 - m["t"]) > MAX_SIGNAL_AGE_MS:
            return
        answered.add(m["cid"])
        if current is not None:
            await current.close()
        pc = current = RTCPeerConnection(config)

        @pc.on("datachannel")
        def on_datachannel(channel):
            Receiver(session, channel, done)

        @pc.on("connectionstatechange")
        async def on_state():
            if pc is current:
                labels = {"connected": "phone connected", "failed": "connection failed – waiting for phone to retry"}
                if pc.connectionState in labels:
                    print(f"  {labels[pc.connectionState]}", flush=True)

        await pc.setRemoteDescription(RTCSessionDescription(sdp=m["sdp"], type="offer"))
        await pc.setLocalDescription(await pc.createAnswer())  # aiortc gathers all candidates here
        answer = box.seal({"type": "answer", "cid": m["cid"], "sdp": pc.localDescription.sdp}, "to-phone")
        await asyncio.to_thread(publish, to_phone, answer)

    async def signalling():
        while True:
            text = await inbox.get()
            try:
                await handle(text)
            except Exception as e:  # noqa: BLE001 - keep serving other attempts
                print(f"  could not answer phone: {e}", flush=True)

    task = asyncio.create_task(signalling())
    try:
        await done.wait()
        await asyncio.sleep(0.5)  # let "bye" reach the phone
    finally:
        task.cancel()
        if current is not None:
            await current.close()


# ---------------------------------------------------------------- post-processing

def run_perspec(pages: list[Path]) -> list[Path]:
    print("\nOpening Perspec. For each page: adjust the corners if needed, press Enter to save.")
    subprocess.run(["perspec", "fix", *map(str, pages)], check=False)
    fixed = []
    for p in pages:
        candidates = sorted(c for c in p.parent.glob(f"{p.stem}-fixed.*") if c.suffix.lower() != ".pdf")
        if candidates:
            fixed.append(candidates[0])
        else:
            print(f"  {p.name}: no corrected version saved, skipping it")
    return fixed


def open_in_naps2(pages: list[Path], folder: Path) -> None:
    bundle = folder / "pages.pdf"
    print(f"Bundling {len(pages)} page(s) for NAPS2…")
    subprocess.run(
        ["naps2", "console", "--noprofile", "-n", "0", "-f",
         "-i", ";".join(map(str, pages)), "-o", str(bundle)],
        check=True,
    )
    print("Opening NAPS2 – reorder, OCR and save your PDF there.")
    subprocess.Popen(["naps2", str(bundle)], start_new_session=True,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def main() -> None:
    ap = argparse.ArgumentParser(prog="phonescan", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--page-url", default=os.environ.get("PHONESCAN_PAGE_URL", DEFAULT_PAGE_URL),
                    help="where docs/index.html is hosted")
    ap.add_argument("--relay", default=DEFAULT_RELAY, help="ntfy server used to exchange connection details")
    ap.add_argument("--ice-servers", type=Path, default=os.environ.get("PHONESCAN_ICE_SERVERS"),
                    help='JSON file: [{"urls": [...], "username": ..., "credential": ...}] (e.g. a TURN server)')
    ap.add_argument("--dir", type=Path, default=Path.home() / "scans", help="where sessions are stored")
    ap.add_argument("--no-perspec", action="store_true", help="skip Perspec, send the raw photos to NAPS2")
    ap.add_argument("--no-postprocess", action="store_true", help="only receive the photos")
    ap.add_argument("--print-url", action="store_true", help="also print the phone URL (contains the key)")
    args = ap.parse_args()

    if not args.page_url:
        sys.exit("Set the phone page URL with --page-url")

    folder = args.dir / datetime.now().strftime("%Y-%m-%d_%H%M%S")
    folder.mkdir(parents=True, exist_ok=True)
    session = Session(folder, args.relay.rstrip("/"))
    if args.ice_servers:
        servers = json.loads(Path(args.ice_servers).read_text())
        session.ice_servers = [{**x, "urls": [x["urls"]] if isinstance(x["urls"], str) else x["urls"]} for x in servers]

    fragment = f"s={session.session_id}&k={b64u_enc(session.key)}"
    if session.relay != DEFAULT_RELAY:
        fragment += f"&r={session.relay}"
    url = f"{args.page_url}#{fragment}"
    subprocess.run(["qrencode", "-t", "ansiutf8", "-m", "2", url], check=False)
    if args.print_url:
        print(url)
    print("Scan the QR code with your phone (any network works).")
    print(f"Photos are saved to {folder}")
    print("Tap 'Done' on the phone (or press Ctrl-C here) when you are finished.\n", flush=True)

    logging.basicConfig(level=logging.WARNING)
    try:
        asyncio.run(serve(session, asyncio.Event()))
    except KeyboardInterrupt:
        print()

    pages = [session.pages[i] for i in sorted(session.pages)]
    if not pages:
        print("No pages received.")
        return
    if args.no_postprocess:
        return
    if not args.no_perspec:
        pages = run_perspec(pages)
        if not pages:
            print(f"Nothing was saved in Perspec. The original photos are in {folder}")
            return
    open_in_naps2(pages, folder)


if __name__ == "__main__":
    main()
