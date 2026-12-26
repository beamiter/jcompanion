#!/usr/bin/env python3
"""Sample one Calm blink from a real, default-cat, 1x private X11 frontend.

The input images are unmodified root screenshots. An open/closed/open
sequence must restore the initial body exactly. Only two narrow groups of
columns in the eye region may change. This checks sampled presentation,
not a physical scanout duration or a CPU budget. Requires Pillow with XCB.
"""

import argparse
import itertools
import json
import os
import shlex
import time
from pathlib import Path
from types import SimpleNamespace

from native_windows import FAMILY, SESSION, NativeSession, anvil_cat_ink, cat_ink, rgb_pixels, sha
from PIL import Image, ImageChops, ImageGrab


def ink_bounds(image, app, geometry):
    x, y, w, h = geometry
    if app == "aether":
        # Exclude animated WebKit chrome immediately above the native strip.
        area = (x, y + h - 70, x + 250, y + h)
    elif app == "frost":
        area = (x, y + h - 400, x + 350, y + h)
    elif app == "ember":
        area = (x + w - 500, y + h - 450, x + w, y + h)
    else:
        area = (x, y + 320, x + w, y + h - 50)
    region = image.crop(area).convert("RGB")
    classify = anvil_cat_ink if app == "anvil" else cat_ink
    colors = {
        c for _, c in region.getcolors(region.width * region.height) if classify(c)
    }
    points = [
        divmod(i, region.width) for i, c in enumerate(rgb_pixels(region)) if c in colors
    ]
    if len(points) < 20:
        raise AssertionError("missing default-cat body")
    ys, xs = zip(*points)
    if max(xs) - min(xs) >= 319 or max(ys) - min(ys) >= 259:
        raise AssertionError("ambiguous default-cat extent")
    return (
        area[0] + min(xs),
        area[1] + min(ys),
        area[0] + max(xs) + 1,
        area[1] + max(ys) + 1,
    )


def check_eyes(before, closed, after):
    if (
        not before.size == after.size == closed.size
        or ImageChops.difference(before, after).getbbox()
    ):
        raise AssertionError("the open body did not return to its original cells")
    delta = ImageChops.difference(before, closed)
    box = delta.getbbox()
    if not box:
        raise AssertionError("no change to the eyes")
    left, top, right, bottom = box
    columns, _ = delta.getprojection()
    groups = [len(list(g)) for changed, g in itertools.groupby(columns) if changed]
    if (
        len(groups) != 2
        or max(groups) > 12
        or abs(groups[0] - groups[1]) > 2
        or not (0 < left < right < before.width)
        or not (0 < top < bottom < 0.65 * before.height)
        or bottom - top >= 35
    ):
        raise AssertionError(
            f"change outside the expected eye regions: {box}, {groups}"
        )
    return box


def verify(root, report):
    events = report["events"]
    if len(events) != 3:
        raise AssertionError("expected exactly one closure and one reopening")
    bodies = []
    for event in events:
        p = root / event["screenshot"]
        if p.parent != root or p.is_symlink() or sha(p) != event["sha256"]:
            raise AssertionError("invalid or modified screenshot")
        with Image.open(p) as image:
            bodies.append(image.crop(report["ink_bounds"]).convert("RGB"))
    # A broad sample-time window allows for compositor and capture latency.
    if not 80 <= events[2]["ms"] - events[1]["ms"] <= 500:
        raise AssertionError("abnormal eyelid hold")
    return check_eyes(*bodies)


def observe(image, bounds, baseline, previous):
    """Compare the complete body, retaining the box only as a diagnostic.

    Two different drawings can have the same difference bounds, e.g. when
    stable edge pixels surround an eye that reopens. Keep both captures.
    """
    current = image.crop(bounds)
    change = ImageChops.difference(current, baseline).getbbox()
    distinct = (
        previous is None
        or ImageChops.difference(current, previous).getbbox() is not None
    )
    return current, change, distinct


def record(session, app, report):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        state = session.journal()
        if state and state["phase"] == "active":
            token = state["possible_body"]
            if token and token["host_id"].startswith(app + "-"):
                break
        time.sleep(0.05)
    else:
        raise AssertionError("no active owner")

    start = time.monotonic()
    time.sleep(2)  # let the startup transfer finish
    geometry = session.window_geometry(session.windows[app])
    display = session.env["DISPLAY"]
    original = ImageGrab.grab(xdisplay=display).convert("RGB")
    original.save(session.root / "before.png")
    bounds = ink_bounds(original, app, geometry)
    baseline = original.crop(bounds)
    report.update(geometry=geometry, ink_bounds=bounds, observations=[], events=[])
    held = []
    previous = None
    when = start + 3.5
    while time.monotonic() < start + 12.5:
        time.sleep(max(0, when - time.monotonic()))
        now = time.monotonic()
        image = ImageGrab.grab(xdisplay=display).convert("RGB")
        pos = round((now - start) * 1000)
        state = session.journal()
        if not state or state["phase"] != "active" or state["possible_body"] != token:
            raise AssertionError("residence changed during the sample")
        previous, change, distinct = observe(image, bounds, baseline, previous)
        if distinct:
            held.append((change, pos, image))
        report["observations"].append([pos, change])
        if len(held) > 3 or (
            len(held) == 3 and change is None and pos > held[-1][1] + 600
        ):
            break
        when = now + 0.06
    for i, (diff, ms, image) in enumerate(held):
        p = session.root / f"event-{i}.png"
        image.save(p)
        report["events"].append(
            {"ms": ms, "diff": diff, "screenshot": p.name, "sha256": sha(p)}
        )
    if session.window_geometry(session.windows[app]) != geometry:
        raise AssertionError("window moved during the sample")
    report["eye_bounds"] = verify(session.root, report)


def run(args):
    app = args.app
    gtk = app in ("anvil", "forge")
    session = NativeSession(
        SimpleNamespace(
            host=[(app, args.binary)],
            wm=args.wm,
            daemon=args.daemon,
            shell=None if gtk else args.shell,
            renderer="cairo",
            compositor="glx",
            screen="1400x1000" if gtk else "1600x1100",
            frame_sync=True,
            task_canvas=False,
            performance_run=True,
            family=app == "aether",
            aether_fixtures=args.aether_fixtures,
        )
    )
    report = {"passed": False, "app": app, "binary_sha256": session.binary_hashes}
    print(session.root, flush=True)
    try:
        session.start_display()
        if gtk:
            config = session.root / "config" / app / "config.toml"
            config.write_text(
                config.read_text().replace('shell = "/bin/sh"', 'shell = "/bin/bash"')
                + 'terminal_mode = "block"\n'
            )
            integration = args.integration.resolve(strict=True)
            (session.root / "user/.bashrc").write_text(
                f"source {shlex.quote(str(integration))}\n"
            )
            session.env["SHELL"] = "/bin/bash"
            session.env.pop("BASH_ENV", None)
        else:
            session.launch_host(
                0, place_window=None if app == "aether" else session.place_pair
            )
        session.daemon = session.launch(
            "daemon",
            [str(session.binaries["jcompaniond"]), str(session.root / "profile")],
        )
        if gtk:
            session.launch_host(0)
        record(session, app, report)
        report["passed"] = True
    finally:
        session.close()
        (session.root / "blink.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=sorted(FAMILY), required=True)
    for key in ("daemon", "binary", "wm"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--shell", type=Path)
    parser.add_argument("--integration", type=Path)
    projects = Path(__file__).resolve().parents[2]
    parser.add_argument(
        "--aether-fixtures",
        type=Path,
        default=projects / "aether/scripts/test-two-local-webkit.py",
    )
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    if args.app not in ("anvil", "forge") and not args.shell:
        parser.error("pass --shell with the path to jsh")
    if not args.integration:
        args.integration = (
            projects / args.app / "scripts/shell-integration" / (args.app + ".bash")
        )
    run(args)
