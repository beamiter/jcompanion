"""Extra appearance journey for native_windows.py --family --appearance-trip.

All peers are running before the change. Only controls on Aether's real card
select the skin. The fixture checks exact grants and default/Fox pixels in
the previously observed slots, not arbitrary skins or continuous scanout.
"""

import json
import time

from check_native_handoff import check_png, check_timeline, region, require
from native_windows import FAMILY, NativeSession, anvil_cat_ink, cat_ink, rgb_pixels
from PIL import Image


def fox_ink(color):
    # Orange accent and outline blends over the dark native surfaces.
    # Avoid achromatic labels, the blue controls and saturated red warnings.
    r, g, b = color
    return (
        r >= 104
        and g >= 72
        and r - g >= 18
        and g - b >= 8
        and 0.29 <= (g - b) / (r - g) <= 1.1
    )


def ink(image, box, matches):
    area = image.crop(box).convert("RGB")
    colors = {
        color for _, color in area.getcolors(area.width * area.height) if matches(color)
    }
    points = [
        divmod(i, area.width) for i, c in enumerate(rgb_pixels(area)) if c in colors
    ]
    if not points:
        return {"count": 0, "box": None}
    ys, xs = zip(*points)
    return {
        "count": len(points),
        "box": [
            box[0] + min(xs),
            box[1] + min(ys),
            box[0] + max(xs) + 1,
            box[1] + max(ys) + 1,
        ],
    }


def locations(folder, report):
    # Calibrate each search area on the first pass. Use the same box when
    # checking the old owner after each transfer, including the return.
    places = {}
    timeline = check_timeline(report)
    for app, index in zip(report["visiting_order"], timeline["settled"], strict=True):
        sample = report["samples"][index]
        area = region(app, sample["window_geometries"][app])
        with Image.open(folder / sample["screenshot"]) as image:
            body = ink(image, area, anvil_cat_ink if app == "anvil" else cat_ink)
        require(body["count"] >= 20, f"no reference ink in {app}")
        x, y, right, bottom = body["box"]
        places[app] = [
            max(area[0], x - 75),
            max(area[1], y - 70),
            min(area[2], right + 75),
            min(area[3], bottom + 70),
        ]
    return places


def scores(folder, sample, boxes):
    with Image.open(folder / sample["screenshot"]) as image:
        return {name: ink(image, box, fox_ink) for name, box in boxes.items()}


def validate(folder, report, result):
    """Recompute image evidence, token continuity and preference receipts."""
    owners = dict(zip(report["visiting_order"], report["tokens"], strict=True))

    def same_host(token, name):
        return all(
            token[key] == owners[name][key]
            for key in ("host_id", "incarnation", "surface_id")
        )

    boxes = locations(folder, report)
    require(boxes == result["regions"], "unexpected search bounds")
    layout = report["samples"][-1]["window_geometries"].copy()
    previous = report["tokens"][-1]
    start = result["before"]
    check_png(folder, start, layout)
    state = start["journal"]
    require(
        start["visible_body_windows"] == ["aether"] and state["phase"] == "active",
        "Aether did not own the initial body",
    )
    if state["possible_body"] != previous:
        NativeSession.verify_transfer(state, previous)
    previous = state["possible_body"]
    last_ms = start["elapsed_ms"]
    require(
        last_ms >= report["samples"][-1]["elapsed_ms"]
        and same_host(previous, "aether"),
        "wrong initial host or time",
    )
    original = result["start"]
    require(
        (original["skin"], original["motion"]) == ("cat", "calm")
        and original["epoch"] == previous["epoch"]
        and not original["night"]
        and not original["quiet"],
        "unexpected initial settings",
    )
    order = ["aether", "anvil", "forge", "ember", "frost", "aether"]
    require(
        set(order) == FAMILY and len(result["events"]) == len(order),
        "incomplete appearance trip",
    )
    for index, (name, event) in enumerate(zip(order, result["events"], strict=True)):
        sample = event["sample"]
        check_png(folder, sample, layout)
        require(not sample["visible_body_windows"], "old cat pixels still visible")
        state = sample["journal"]
        current = state["possible_body"]
        require(
            state["phase"] == "active"
            and same_host(current, name)
            and sample["elapsed_ms"] > last_ms,
            "unexpected Fox owner or stale sample",
        )
        last_ms = sample["elapsed_ms"]
        if index:
            NativeSession.verify_transfer(state, previous)
        else:
            require(previous == current, "applying appearance moved the body")
        previous = current
        profile = event["appearance"]
        require(
            profile["skin"] == "fox"
            and profile["motion"] == "static"
            and not profile["quiet"]
            and not profile["night"]
            and profile["profile_revision"] == original["profile_revision"] + 1
            and profile["epoch"] == current["epoch"],
            "missing shared appearance",
        )
        measured = scores(folder, sample, boxes)
        require(measured == event["fox"], "unexpected Fox measurement")
        require(
            [h for h, v in measured.items() if v["count"] >= 20] == [name],
            f"ambiguous Fox ink for {name}",
        )
    final = result["after"]
    check_png(folder, final, layout)
    require(
        final["visible_body_windows"] == ["aether"]
        and final["journal"]["possible_body"] == previous
        and final["elapsed_ms"] > last_ms
        and final["journal"]["phase"] == "active",
        "incorrect restored body",
    )
    restored = result["restored"]
    require(
        (restored["skin"], restored["motion"]) == ("cat", "calm")
        and restored["epoch"] == previous["epoch"]
        and not restored["quiet"]
        and not restored["night"]
        and restored["profile_revision"] == original["profile_revision"] + 2,
        "appearance not restored",
    )


def wait_for(label, condition):
    deadline = time.monotonic() + 18
    while time.monotonic() < deadline:
        observation = condition()
        if observation:
            return observation
        time.sleep(0.05)
    raise AssertionError(label)


def profile(session):
    data = json.loads((session.root / "profile" / "residence.json").read_text())
    return {
        key: data[key]
        for key in ("skin", "motion", "profile_revision", "quiet", "night", "epoch")
    }


def select(session, skin, motion):
    driver = session.aether_driver
    driver.click("#eva-open")
    wait_for(
        "appearance not available",
        lambda: driver.execute(
            "return !document.querySelector('#eva-appearance').hidden"
        ),
    )
    if not driver.execute("return document.querySelector('#eva-appearance').open"):
        driver.click("#eva-appearance > summary")
    old = profile(session)
    driver.click(f'#eva-skin option[value="{skin}"]')
    driver.click(f'#eva-motion option[value="{motion}"]')
    wait_for(
        "appearance cannot be applied",
        lambda: driver.execute(
            "return !document.querySelector('#eva-look-apply').disabled"
        ),
    )
    require(
        profile(session) == old, "draft settings changed the coordinator before Apply"
    )
    driver.click("#eva-look-apply")

    def confirmed():
        state = profile(session)
        return (
            state["skin"] == skin
            and state["motion"] == motion
            and driver.execute(
                """
            return document.querySelector('#eva-look-apply').disabled &&
              document.querySelector('#eva-skin').value===arguments[0] &&
              document.querySelector('#eva-motion').value===arguments[1]
        """,
                [skin, motion],
            )
        )

    wait_for("appearance was not confirmed", confirmed)
    driver.click("#eva-close")


def run(session, base):
    """Leave the original family samples separate from the second tour."""
    result = {"passed": False, "events": []}
    folder = session.root
    try:
        boxes = result["regions"] = locations(folder, base)
        session.focus("aether")
        previous = base["tokens"][-1]
        if previous["host_id"].startswith("aether-"):
            token = previous
            result["before"] = base["samples"][-1]
        else:
            token = session.wait_transfer("aether", previous)
            result["before"] = session.samples[-1]
        result["start"] = profile(session)
        select(session, "fox", "static")
        for app in ("aether", "anvil", "forge", "ember", "frost", "aether"):
            if not token["host_id"].startswith(app + "-"):
                session.focus(app)

                def active(name=app):
                    state = session.journal()
                    if (
                        state
                        and state["phase"] == "active"
                        and state["possible_body"]["host_id"].startswith(name + "-")
                    ):
                        return state
                    return None

                state = wait_for(f"{app} not active", active)
                session.verify_transfer(state, token)
                token = state["possible_body"]
            time.sleep(1.45)
            sample = session.capture("fox-" + app)
            session.verify_tiling(sample)
            result["events"].append(
                {
                    "sample": sample,
                    "appearance": profile(session),
                    "fox": scores(folder, sample, boxes),
                }
            )
        select(session, "cat", "calm")
        require(
            session.wait_transfer("aether") == token,
            "restoring preferences changed the grant",
        )
        result["after"] = session.samples[-1]
        result["restored"] = profile(session)
        validate(folder, base, result)
        result["passed"] = True
    finally:
        (folder / "appearance.json").write_text(json.dumps(result, indent=2) + "\n")
