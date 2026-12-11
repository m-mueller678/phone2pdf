# phonescan

Photograph document pages with your Android phone; crop, clean up and export them
as a PDF on your Linux desktop. One QR code scan connects the two. No app on the phone,
and the devices don't need to share a network.

```
nix run github:m-mueller678/phone2pdf            # show a QR code, receive photos
nix run github:m-mueller678/phone2pdf -- a.jpg   # open existing photos instead
```

## Using it

1. Scan the QR code. The phone opens a camera page: tap the shutter for each page.
2. The desktop switches to the editor as soon as the first page arrives.
   - The list on the left holds the pages (reorder with Up/Down, Remove, or Del).
   - The main view shows the page dewarped, inside a dashed outline, with the rest of
     the photo around it (20 % of the view). The page is detected automatically.
   - Drag a corner to adjust the crop; a magnifier shows the area under it.
   - Rotate left/right (`Shift+R` / `R`), presets Original / Color / Gray / B/W (`1`–`4`).
3. **Export PDF** writes `scan-<date>.pdf` into the session folder (`./scans/<date_time>/`, relative to where you start
   phonescan; it also holds the received photos and a `capture.log`).

`phonescan --export out.pdf --preset bw a.jpg b.jpg` auto-crops and exports without a window.

## How it works

```
GitHub Pages (docs/index.html) ──1. phone loads the page
desktop ◄──2. encrypted offer/answer via ntfy.sh──► phone
desktop ◄══3. direct WebRTC data channel (DTLS)══► phone   photos
```

- The QR code links to `https://m-mueller678.github.io/phone2pdf/#s=<session>&k=<key>`.
  The part after `#` never leaves the phone.
- WebRTC connection details are exchanged through [ntfy.sh](https://ntfy.sh), encrypted
  with AES-GCM using `k`, so the relay only sees ciphertext.
- Photos travel peer-to-peer over an end-to-end encrypted WebRTC data channel.

Desktop crates: egui/eframe (GUI), webrtc-rs, reqwest, doc-quad (page detection),
imageproc (perspective warp), lopdf (PDF).

## Options

| Option | Purpose |
|---|---|
| `--page-url URL` / `$PHONESCAN_PAGE_URL` | where `docs/index.html` is hosted |
| `--ice-servers FILE` / `$PHONESCAN_ICE_SERVERS` | JSON list of STUN/TURN servers, e.g. `[{"urls": "turn:…", "username": "…", "credential": "…"}]` |
| `--relay URL` | a different (e.g. self-hosted) ntfy server |
| `--preset NAME` | initial preset: `original`, `color`, `gray`, `bw` |
| `--dir DIR` | where sessions are stored (default `./scans`) |
| `--headless` | receive without a window, exit when the phone taps Done |

If the phone can't connect directly (strict mobile network, guest Wi-Fi, desktop
firewall on the same Wi-Fi), add a TURN server with `--ice-servers`. TURN only relays
encrypted traffic.

## Development

```
nix develop
cargo run --release -- photo.jpg   # iterate on the editor with an existing photo
cargo build --release && python tests/e2e.py   # headless Chromium plays the phone
```
