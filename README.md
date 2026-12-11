# phonescan

Photograph document pages with your Android phone and get them on your Linux desktop
for post-processing (Perspec) and PDF assembly (NAPS2). One QR code scan connects them.
No app on the phone, and the phone and desktop don't need to be on the same network.

```
nix run github:m-mueller678/phone2pdf
```

## How it works

```
GitHub Pages (docs/index.html) ──1. phone loads the page
desktop ◄──2. encrypted offer/answer via ntfy.sh──► phone
desktop ◄══3. direct WebRTC data channel (DTLS)══► phone   photos
```

- The QR code links to `https://m-mueller678.github.io/phone2pdf/#s=<session>&k=<key>`.
  The part after `#` never leaves the phone.
- The two devices exchange WebRTC connection details through [ntfy.sh](https://ntfy.sh),
  encrypted with AES-GCM using `k`, so the relay only sees ciphertext.
- Photos travel peer-to-peer over an end-to-end encrypted WebRTC data channel.
- On the desktop, `Done` (or Ctrl-C) opens **Perspec** to confirm page corners
  (Enter = save), then opens the corrected pages in **NAPS2** for reordering, OCR and export.

Photos are stored in `~/scans/<date_time>/`.

## Options

| Option | Purpose |
|---|---|
| `--page-url URL` / `$PHONESCAN_PAGE_URL` | where `docs/index.html` is hosted |
| `--ice-servers FILE` / `$PHONESCAN_ICE_SERVERS` | JSON list of STUN/TURN servers, e.g. `[{"urls": "turn:…", "username": "…", "credential": "…"}]` |
| `--relay URL` | a different (e.g. self-hosted) ntfy server |
| `--no-perspec` | skip Perspec, send the raw photos to NAPS2 |
| `--no-postprocess` | only receive the photos |
| `--dir DIR` | where sessions are stored |

If the phone can't connect directly (strict mobile network, guest Wi-Fi, desktop
firewall on the same Wi-Fi), add a TURN server with `--ice-servers`. TURN only relays
encrypted traffic.

## Development

```
nix develop
python tests/e2e.py   # headless Chromium plays the phone (uses ntfy.sh + STUN)
```

Perspec is AGPL-3.0; unlicensed builds show a 10 s banner per saved image
(see https://github.com/ad-si/Perspec#license).
