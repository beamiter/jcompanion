#!/usr/bin/env python3
"""Check a freshly generated eva_stage example in private Chromium profiles."""

import argparse
import html
import re
import subprocess
import tempfile
from pathlib import Path

SIZES = ((1280, 870), (390, 906), (900, 761), (320, 900))


def check(browser, preview, directory, width, height):
    exercise = Path(__file__).with_name("eva_stage_browser.js").read_text()
    test = preview.replace("</script>", "</script><script>" + exercise + "</script>")
    # Use an iframe to keep the requested CSS viewport even below Chromium's
    # minimum window width. Only the parent title is read for the result.
    page = directory / "check.html"
    page.write_text(
        "<title>RUN</title><style>body{margin:0;overflow:hidden}</style>"
        f'<iframe width="{width}" height="{height}" style="border:none" '
        f'srcdoc="{html.escape(test, quote=True)}"></iframe>'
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
        timeout=120,
        check=True,
    )
    title = re.search(rb"<title>([^<]*)</title>", outcome.stdout)
    status = html.unescape(title[1].decode()) if title else "no document"
    if status != "PASS 672":
        raise AssertionError(f"{width} × {height}: {status}")
    print(f"{width} × {height}  {status}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "preview", type=Path, help="HTML produced by the eva_stage example"
    )
    parser.add_argument("--browser", default="google-chrome")
    args = parser.parse_args()
    source = args.preview.read_text()
    if source.count("</script>") != 1 or 'id="lineup"' not in source:
        parser.error("expected the current eva_stage HTML")
    for w, h in SIZES:
        with tempfile.TemporaryDirectory(prefix="eva-stage-") as folder:
            check(args.browser, source, Path(folder), w, h)
