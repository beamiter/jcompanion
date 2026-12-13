#!/usr/bin/env python3
"""Exercise two work-card performances using a real isolated X11 frontend.

Uses the default dark cat, 1x, a private 1400x920 window, and no provider.
Keep raw screenshots of the original work card, distinct frames and the
restored card. The immediate-mode hosts have no native button names, so the
fixture pins their geometry and verifies actual canvas and editor pixels.
Those two hosts also use xclip on the isolated Xvfb display for full text.
"""

import argparse
import json
import os
import sys
import time
from pathlib import Path
from types import SimpleNamespace

from native_windows import FAMILY, SESSION, NativeSession, cat_ink, sha
from PIL import ImageChops, ImageGrab

DRAFT = "Eva unsent draft"
# Coordinates are window relative. The first two are expression selectors,
# the third is the work card's message editor on the default layout.
CONTROLS = {
    "ember": ((1080, 100), (1180, 100), (454, 418)),
    "frost": ((995, 96), (1082, 96), (440, 176)),
}
SCENES = [
    ("paper_plane", "Paper plane", (13, 31, 57)),
    ("rain_shelter", "Rain shelter", (12, 28, 42)),
]


def require(value, reason):
    if not value:
        raise AssertionError(reason)


def launch(session, app, report):
    gtk = app in ("anvil", "forge")
    if gtk:
        support = (
            Path(__file__).resolve().parents[2]
            / "jterm_core/crates/jterm_gtk_view/tests"
        )
        sys.path.insert(0, str(support))
        from native import (
            Atspi,
            accessible_text,
            first_named,
            start_accessibility,
            wait_for,
        )

        session.env.pop("AT_SPI_BUS_ADDRESS", None)
        session.env.update(
            GTK_A11Y="atspi", GDK_SCALE="1", GDK_DPI_SCALE="1", GTK_IM_MODULE="simple"
        )
    session.start_display()
    if gtk:
        session.launch(
            "atspi",
            ["/usr/libexec/at-spi-bus-launcher", "--launch-immediately", "--a11y=1"],
        )
        os.environ.update(
            DBUS_SESSION_BUS_ADDRESS=session.env["DBUS_SESSION_BUS_ADDRESS"],
            DISPLAY=session.env["DISPLAY"],
        )
        wait_for("private accessibility bus", lambda: start_accessibility() or True)
        session.env["AT_SPI_BUS_ADDRESS"] = os.environ["AT_SPI_BUS_ADDRESS"]
    session.daemon = session.launch(
        "daemon", [str(session.binaries["jcompaniond"]), str(session.root / "profile")]
    )
    session.launch_host(
        0,
        place_window=lambda _, name, w: session.place_fixed(name, w, 20, 28, 1400, 920),
    )
    window = session.windows[app]
    pid = session.window_pids[app]
    require(
        Path(f"/proc/{pid}/exe").samefile(session.binaries[app]),
        "unexpected application",
    )
    session.focus(app)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        state = session.journal()
        if (
            state
            and state["phase"] == "active"
            and state["possible_body"]["host_id"].startswith(app + "-")
        ):
            break
        time.sleep(0.05)
    else:
        raise AssertionError("the active terminal did not receive residence")
    time.sleep(1)

    def click(x, y):
        session.command("xdotool", "mousemove", "--window", window, str(x), str(y))
        time.sleep(0.18)
        session.command("xdotool", "click", "1")

    def type_draft():
        session.command(
            "xdotool", "type", "--clearmodifiers", "--delay", "14", "--", DRAFT
        )

    if gtk:

        def widget(name):
            return wait_for(name, lambda: first_named(pid, name))

        def activate(name):
            require(Atspi.Action.do_action(widget(name).get_action_iface(), 0), name)

        activate("Eva")

        def editor():
            editor = widget("Message Eva")
            rect = Atspi.Component.get_extents(
                editor.get_component_iface(), Atspi.CoordType.WINDOW
            )
            return rect if rect.width > 30 and rect.height > 20 else None

        rect = wait_for("allocated Eva editor", editor)
        buttons = [
            Atspi.Component.get_extents(
                widget(title).get_component_iface(), Atspi.CoordType.WINDOW
            )
            for _, title, _ in SCENES
        ]
        first, last = buttons
        report["scene_buttons"] = [
            [box.x, box.y, box.width, box.height] for box in buttons
        ]
        require(
            abs(first.y - last.y) <= 1
            and abs(first.width - last.width) <= 1
            and first.x + first.width < last.x
            and last.x + last.width <= session.window_geometry(window)[2]
            and last.x + last.width - first.x >= rect.width,
            "scene buttons do not fill two equal columns",
        )
        click(rect.x + rect.width // 2, rect.y + rect.height // 2)
        wait_for(
            "focused Eva editor",
            lambda: first_named(pid, "Message Eva", Atspi.StateType.FOCUSED),
        )
        type_draft()

        def draft_text():
            return accessible_text(widget("Message Eva"))

        wait_for("a draft in the work card", lambda: draft_text() == DRAFT)
        return lambda index: activate(SCENES[index][1]), draft_text
    if app == "aether":
        driver = session.aether_driver
        driver.click("#eva-open")
        driver.type("#eva-message", DRAFT)
        return (
            lambda index: driver.click("#eva-expression-" + SCENES[index][0]),
            lambda: driver.execute(
                "return document.getElementById('eva-message').value"
            ),
        )
    if app == "ember":
        session.command("xdotool", "key", "--clearmodifiers", "alt+shift+e")
    else:
        click(1336, 20)
    time.sleep(0.75)
    click(*CONTROLS[app][2])
    type_draft()

    def copy_editor():
        # Check the entire field. A previous copy must never hide a lost
        # draft or an editor which didn't take focus after a scene.
        require(
            session.env["DISPLAY"] != os.environ.get("DISPLAY"),
            "expected a private clipboard",
        )
        marker = session.root / "clipboard-marker"
        marker.write_text("before-copy")
        session.launch(
            "clipboard-" + str(time.monotonic_ns()),
            ["xclip", "-quiet", "-selection", "clipboard", "-in", str(marker)],
        )

        def read_until(condition):
            deadline = time.monotonic() + 3
            while time.monotonic() < deadline:
                copy = session.command(
                    "xclip", "-selection", "clipboard", "-out", check=False
                )
                if copy.returncode == 0 and condition(copy.stdout):
                    return copy.stdout
                time.sleep(0.05)
            raise AssertionError("private clipboard did not change")

        read_until(lambda text: text == "before-copy")
        click(*CONTROLS[app][2])
        session.command(
            "xdotool",
            "key",
            "--clearmodifiers",
            "--delay",
            "100",
            "ctrl+a",
            "ctrl+c",
            "Right",
        )
        return read_until(lambda text: text != "before-copy")

    return lambda index: click(*CONTROLS[app][index]), copy_editor


def grab(session):
    return ImageGrab.grab(xdisplay=session.env["DISPLAY"]).convert("RGB")


def sample_entry(session, report, name, image, **details):
    path = session.root / (name + ".png")
    image.save(path)
    state = session.journal()
    require(
        state["phase"] == "active" and state["possible_body"] == report["owner"],
        "owner changed",
    )
    report["samples"].append(
        {"label": name, "screenshot": path.name, "sha256": sha(path), **details}
    )


def stage_visible(region, bg):
    # Dark WGPU backgrounds can dither a single sample by one level. Require
    # an exact match over the bulk of the drawing surface instead.
    pixels = region.width * region.height
    return sum(n for n, c in region.getcolors(pixels) if c == bg) > 0.80 * pixels


def changed_ink(first, second):
    # Ignore dithering, not motion. A visible cluster has to change.
    delta = ImageChops.difference(first, second).convert("L")
    return sum(delta.histogram()[24:]) >= 20


def rain_pixels(image, geometry, app):
    # A large blank panel also matches the background. Require the gold
    # canopy in the upper half and cat pixels below it at both sizes.
    x, y, w, h = geometry
    upper = image.crop((x + 10, y + 63, x + w - 10, y + h // 2))
    lower = image.crop((x + 10, y + h // 2, x + w - 10, y + h - 20))
    pixels = {
        "canopy": sum(
            n
            for n, (r, g, b) in upper.getcolors(w * h)
            if r > 110 and r - g > 20 and g - b > 20
        ),
        "cat": sum(n for n, color in lower.getcolors(w * h) if cat_ink(color)),
    }
    if app in ("anvil", "forge"):
        # In this 1x layout Anvil has a title bar above the stage.
        # Sample inside the button, excluding its bright focus outline.
        top = y + (42 if app == "anvil" else 0)
        close = image.crop((x + w - 111, top + 19, x + w - 20, top + 39))
        pixels["close_text"] = sum(
            n for n, color in close.getcolors(w * h) if min(color) >= 175
        )
    return pixels


def resize_rain(session, report, start, bg):
    window = session.windows[report["app"]]
    x, y, w, h = report["geometry"]
    # Stay above the GTK workspaces' native minimum while leaving less
    # than the wide stage's required height below its header.
    small = (720, 390) if report["app"] in ("anvil", "forge") else (465, 346)
    for label, width, height in [("small", *small), ("large", w, h)]:
        session.command("xdotool", "windowsize", window, str(width), str(height))
        session.command("xdotool", "windowmove", window, str(x), str(y))
        time.sleep(0.32)
        while time.monotonic() < start + 4.5:
            geometry = session.window_geometry(window)
            a, b, cw, ch = geometry
            fits = (
                cw <= 800 and ch <= 400
                if label == "small"
                else geometry == (x, y, w, h)
            )
            if fits:
                image = grab(session)
                region = image.crop((a + 12, b + 63, a + cw - 12, b + ch - 24))
                pixels = rain_pixels(image, geometry, report["app"])
                if (
                    stage_visible(region, bg)
                    and min(pixels.values()) >= 20
                    and session.window_geometry(window) == geometry
                ):
                    sample_entry(
                        session,
                        report,
                        "rain_shelter-" + label,
                        image,
                        geometry=geometry,
                        pixels=pixels,
                        elapsed_ms=round((time.monotonic() - start) * 1000),
                    )
                    break
            time.sleep(0.08)
        else:
            sample_entry(session, report, "resize-error", grab(session))
            raise AssertionError(f"missing {label} rain shelter after resizing")


def run(args):
    app = args.app
    session = NativeSession(
        SimpleNamespace(
            host=[(app, args.binary)],
            wm=args.wm,
            daemon=args.daemon,
            shell=args.shell,
            renderer="cairo",
            compositor="glx",
            screen="1460x1000",
            frame_sync=True,
            task_canvas=False,
            performance_run=True,
            family=app == "aether",
            aether_fixtures=args.aether_fixtures,
        )
    )
    report = {
        "app": app,
        "passed": False,
        "samples": [],
        "draft_readbacks": [],
        "binary_sha256": session.binary_hashes,
    }
    print(session.root, flush=True)
    try:
        activate, draft_text = launch(session, app, report)
        report["owner"] = session.journal()["possible_body"]
        x, y, w, h = session.window_geometry(session.windows[app])
        report["geometry"] = [x, y, w, h]
        require((w, h) == (1400, 920), "window size changed")
        history = session.root / "state/jsh/executions.jsonl"
        before = sha(history) if history.exists() else None
        time.sleep(0.65)
        first = grab(session)
        sample_entry(session, report, "work-card", first)
        require(draft_text() == DRAFT, "draft not present")
        report["draft_readbacks"].append("work-card")
        # Ignore the header, close control, borders and any pointer tooltip.
        region = (x + 20, y + 120, x + w - 20, y + h - 70)
        for i, (name, _, bg) in enumerate(SCENES):
            activate(i)
            start = time.monotonic()
            original = None
            while time.monotonic() - start < 3.9:
                image = grab(session)
                visible = image.crop(region)
                if stage_visible(visible, bg):
                    if original is None:
                        original = visible
                        sample_entry(session, report, name, image)
                    elif changed_ink(visible, original):
                        sample_entry(session, report, name + "-next", image)
                        break
                time.sleep(0.105)
            else:
                sample_entry(session, report, name + "-error", grab(session))
                raise AssertionError(f"missing or stationary performance {name}")
            if i == 0:
                session.command("xdotool", "key", "--clearmodifiers", "Escape")
                time.sleep(0.6)
            else:
                resize_rain(session, report, start, bg)
                time.sleep(max(0.0, start + 4.7 - time.monotonic()))
                require(
                    stage_visible(grab(session).crop(region), bg),
                    "rain shelter ended early",
                )
                time.sleep(max(0.0, start + 6.5 - time.monotonic()))
            restored = grab(session)
            sample_entry(session, report, name + "-returned", restored)
            require(
                not stage_visible(restored.crop(region), bg)
                and not changed_ink(
                    first.crop((x + 25, y + 266, x + 70, y + 440)),
                    restored.crop((x + 25, y + 266, x + 70, y + 440)),
                ),
                "work card not restored",
            )
            if app in CONTROLS:
                # Compare only the prefix, away from the caret. An empty or
                # clipped editor is not evidence of preserved text.
                rx, ry = (345, 411) if app == "ember" else (344, 148)
                box = (x + rx, y + ry, x + rx + 72, y + ry + 24)
                previous = first.crop(box)
                require(len(previous.getcolors(72 * 24)) > 8, "editor prefix missing")
                require(
                    not changed_ink(previous, restored.crop(box)),
                    "editor prefix changed",
                )
            require(draft_text() == DRAFT, "draft changed")
            report["draft_readbacks"].append(name + "-returned")
        require(
            (sha(history) if history.exists() else None) == before,
            "unexpected command journal change",
        )
        report["passed"] = True
    finally:
        session.close()
        (session.root / "stages.json").write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--app", choices=sorted(FAMILY), required=True)
    for key in ("binary", "daemon", "wm"):
        parser.add_argument("--" + key, type=Path, required=True)
    parser.add_argument("--shell", type=Path)
    parser.add_argument(
        "--aether-fixtures",
        type=Path,
        default=Path(__file__).resolve().parents[2]
        / "aether/scripts/test-two-local-webkit.py",
    )
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != SESSION:
        parser.error(f"launch with XDG_SESSION_ID={SESSION}")
    if args.app not in ("anvil", "forge") and not args.shell:
        parser.error("pass --shell with the jsh binary")
    run(args)
