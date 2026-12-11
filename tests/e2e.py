"""End-to-end test: headless Chromium plays the phone, phonescan.py the desktop.

Uses the real ntfy.sh relay and STUN server. Run inside `nix develop`:
    python tests/e2e.py
"""

import functools
import re
import subprocess
import sys
import tempfile
import threading
import time
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from PIL import Image
from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parent.parent


def make_images(d: Path) -> list[Path]:
    a = d / "a.jpg"
    Image.effect_noise((3000, 4000), 80).convert("RGB").save(a, quality=95)  # phone-sized photo (~10 MB)
    b = d / "b.jpg"  # stored landscape, EXIF says "rotate 90° CW" → should arrive portrait
    exif = Image.Exif()
    exif[0x0112] = 6
    Image.new("RGB", (1600, 1200), "gray").save(b, quality=90, exif=exif)
    bad = d / "bad.jpg"
    bad.write_bytes(b"this is not an image")
    return [a, b, bad]


def main() -> None:
    tmp = Path(tempfile.mkdtemp(prefix="phonescan-e2e-"))
    a, b, bad = make_images(tmp)

    handler = functools.partial(SimpleHTTPRequestHandler, directory=str(ROOT / "docs"))
    handler.log_message = lambda *args: None
    web = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    threading.Thread(target=web.serve_forever, daemon=True).start()
    page_url = f"http://127.0.0.1:{web.server_port}/"

    desktop = subprocess.Popen(
        [sys.executable, "-I", str(ROOT / "phonescan.py"), "--page-url", page_url, "--print-url",
         "--no-postprocess", "--dir", str(tmp / "scans")],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    log: list[str] = []

    def reader():
        for line in desktop.stdout:
            log.append(line.rstrip())

    threading.Thread(target=reader, daemon=True).start()
    deadline = time.time() + 20
    while not (url := next((l for l in log if l.startswith(page_url + "#")), None)):
        assert time.time() < deadline and desktop.poll() is None, "\n".join(log)
        time.sleep(0.1)

    ok = False
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch()
            page = browser.new_page()
            page.on("console", lambda m: print("  [phone]", m.text))
            page.goto(url)
            t0 = time.time()
            expect(page.locator("#conn")).to_have_text("connected", timeout=40_000)
            print(f"connected after {time.time() - t0:.1f}s")
            assert "#" not in page.url, "key should be removed from the address bar"

            t0 = time.time()
            page.set_input_files("#pick", [str(a), str(b)])
            expect(page.locator("#status")).to_have_text("2 page(s) on the desktop.", timeout=30_000)
            print(f"sent {(a.stat().st_size + b.stat().st_size) / 1e6:.1f} MB in {time.time() - t0:.1f}s")
            page.set_input_files("#pick", [str(bad)])
            expect(page.locator(".page.failed")).to_have_count(1, timeout=30_000)

            page.click("#done")
            expect(page.locator("#finished")).to_be_visible(timeout=10_000)
            browser.close()

        desktop.wait(timeout=15)
        folder = next((tmp / "scans").iterdir())
        files = sorted(f.name for f in folder.iterdir())
        assert files == ["page-0001.jpg", "page-0002.jpg"], files
        assert Image.open(folder / "page-0001.jpg").size == (3000, 4000)
        assert Image.open(folder / "page-0002.jpg").size == (1200, 1600), "EXIF rotation not applied"
        ok = True
    finally:
        if desktop.poll() is None:
            desktop.kill()
        print("--- desktop output ---")
        print("\n".join(l for l in log if not re.search("[█▀▄]", l)))
    print("PASS" if ok else "FAIL")


if __name__ == "__main__":
    main()
