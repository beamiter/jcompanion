#!/usr/bin/env python3
"""Check a freshly generated eva_stage example in private Chromium profiles."""

import argparse
import html
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

SIZES = ((1280, 870), (390, 906), (900, 761), (320, 900))
TIMEOUT_SECONDS = 120


def verify(width, height, status):
    if status != "PASS 720":
        raise AssertionError(f"{width} × {height}: {status}")
    print(f"{width} × {height}  {status}", flush=True)


def check_cli(browser, test, directory, width, height):
    # Keep the requested CSS viewport even below Chromium's minimum window
    # width. Only the parent title is read for the result.
    page = directory / "check.html"
    page.write_text(
        '<meta charset="utf-8"><title>RUN</title><style>body{margin:0;overflow:hidden}</style>'
        f'<iframe width="{width}" height="{height}" style="border:none" '
        f'srcdoc="{html.escape(test, quote=True)}"></iframe>',
        encoding="utf-8",
    )
    outcome = subprocess.run(
        [
            browser,
            "--headless",
            "--disable-background-networking",
            "--disable-gpu",
            "--no-first-run",
            "--disable-extensions",
            f"--user-data-dir={directory / 'profile'}",
            f"--window-size={width},{height}",
            "--dump-dom",
            page.as_uri(),
        ],
        capture_output=True,
        timeout=TIMEOUT_SECONDS,
        check=True,
    )
    title = re.search(rb"<title>([^<]*)</title>", outcome.stdout)
    verify(width, height, html.unescape(title[1].decode()) if title else "no document")


def check_playwright(browser, test):
    # Keep Playwright optional. set_content needs neither file:// nor a server.
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as exc:
        raise SystemExit("--playwright requires the Python playwright package") from exc

    with sync_playwright() as api:
        chromium = api.chromium.launch(executable_path=browser, headless=True)
        try:
            for width, height in SIZES:
                # Each page has a private context and an exact CSS viewport.
                page = chromium.new_page(viewport={"width": width, "height": height}, offline=True)
                errors = []
                page.on("pageerror", lambda error: errors.append(error))
                try:
                    page.set_content(test, timeout=TIMEOUT_SECONDS * 1000)
                    verify(width, height, str(errors[0]) if errors else page.title())
                finally:
                    page.close()
        finally:
            chromium.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "preview", type=Path, help="HTML produced by the eva_stage example"
    )
    parser.add_argument(
        "--browser", help="Chrome/Chromium executable (default: google-chrome or chromium)"
    )
    parser.add_argument(
        "--playwright",
        action="store_true",
        help="load the page in memory via Python Playwright when file:// is unavailable",
    )
    args = parser.parse_args()
    source = args.preview.read_text(encoding="utf-8")
    if source.count("</script>") != 1 or 'id="lineup"' not in source:
        parser.error("expected the current eva_stage HTML")
    exercise = Path(__file__).with_name("eva_stage_browser.js").read_text(encoding="utf-8")
    test = source.replace("</script>", "</script><script>" + exercise + "</script>")
    if args.browser:
        browser = shutil.which(args.browser)
        if not browser:
            parser.error(f"browser executable not found: {args.browser}")
    else:
        browser = shutil.which("google-chrome") or shutil.which("chromium")
    if args.playwright:
        # With no system binary, use the Chromium installed by Playwright.
        check_playwright(browser, test)
    else:
        if not browser:
            parser.error("Chrome or Chromium required; supply --browser")
        for w, h in SIZES:
            with tempfile.TemporaryDirectory(prefix="eva-stage-") as folder:
                try:
                    check_cli(browser, test, Path(folder), w, h)
                except subprocess.TimeoutExpired as exc:
                    parser.error(
                        f"{w} × {h} timed out after {exc.timeout}s. "
                        "Try --playwright if the browser blocks file:// pages."
                    )
