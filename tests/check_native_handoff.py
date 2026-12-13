#!/usr/bin/env python3
"""Recheck an archived native_windows.py --family report against its PNGs."""

import argparse
import json
from pathlib import Path

from native_windows import FAMILY, NativeSession, anvil_cat_ink, cat_ink, sha
from PIL import Image


def require(value, reason):
    if not value:
        raise ValueError(reason)


def region(host, geometry):
    """Return the independently measured native ink region for the default cat."""
    x, y, w, h = (geometry[key] for key in ("x", "y", "width", "height"))
    if host == "aether":
        return x, y + max(0, h - 80), x + min(w, 250), y + h
    if host == "anvil":
        return x, y + max(0, h - 135), x + min(w, 500), y + h
    return x, y, x + w, y + h


def check_png(folder, sample, layout):
    name = sample["screenshot"]
    path = folder / name
    require(
        path.name == name and path.suffix == ".png" and not path.is_symlink(),
        "invalid PNG path",
    )
    require(sha(path) == sample["sha256"], f"{name} changed")
    counts = {}
    boxes = []
    with Image.open(path) as image:
        require(image.format == "PNG", f"{name} is not a PNG")
        for host, geometry in sample["window_geometries"].items():
            require(
                host in FAMILY and layout.setdefault(host, geometry) == geometry,
                f"{name} has an unexpected or moving window",
            )
            x, y, w, h = (geometry[key] for key in ("x", "y", "width", "height"))
            require(
                0 <= x < x + w <= image.width and 0 <= y < y + h <= image.height,
                f"{name} contains a clipped window",
            )
            for left, top, right, bottom in boxes:
                require(
                    x >= right or x + w <= left or y >= bottom or y + h <= top,
                    f"{name} contains overlapping windows",
                )
            boxes.append((x, y, x + w, y + h))
            area = image.crop(region(host, geometry)).convert("RGB")
            classify = anvil_cat_ink if host == "anvil" else cat_ink
            counts[host] = sum(n for n, c in area.getcolors(w * h) if classify(c))
    require(set(counts) == set(layout), f"{name} lost an earlier window")
    require(
        counts == sample["palette_pixels"], f"{name} disagrees with recorded ink counts"
    )
    visible = [host for host, n in counts.items() if n >= 20]
    require(
        len(visible) <= 1 and visible == sample["visible_body_windows"],
        f"{name} has ambiguous body pixels",
    )


def check_timeline(report):
    """Correlate each settled observation with an exact token and retirement.

    The journal read follows the screenshot. Intermediate grant and removal
    samples may still show the previous surface or no surface.
    """
    route, tokens = report["visiting_order"], report["tokens"]
    require(
        len(route) == len(tokens) == len(FAMILY) + 1
        and set(route[:-1]) == FAMILY
        and route[0] == route[-1],
        "incomplete round trip",
    )
    require(tokens[0]["host_id"] == tokens[-1]["host_id"], "different original host")
    samples = report["samples"]
    require(
        samples
        and samples[0]["label"] == "daemon-absent"
        and samples[0]["journal"] is None
        and not samples[0]["visible_body_windows"],
        "missing coordinator-absent control",
    )
    settled, held = [], []
    previous_ms = -1
    for index, sample in enumerate(samples):
        require(sample["elapsed_ms"] > previous_ms, "out-of-order captures")
        previous_ms = sample["elapsed_ms"]
        if index == 0:
            continue
        state = sample["journal"]
        visible = sample["visible_body_windows"]
        label = sample["label"]
        if label == "frozen-" + route[0]:
            require(
                len(settled) == 1
                and state["possible_body"] == tokens[0]
                and visible in ([], [route[0]]),
                "owner changed while frozen",
            )
            if state["phase"] == "awaiting_removal_proof":
                held.append(index)
            continue
        step = len(settled)
        require(
            step < len(route) and label == "waiting-" + route[step],
            "unexpected visit order",
        )
        target, token = route[step], tokens[step]
        if state and state["phase"] == "active" and visible == [target]:
            require(
                state["possible_body"] == token
                and token["host_id"].startswith(target + "-"),
                "settled token mismatch",
            )
            if step:
                NativeSession.verify_transfer(state, tokens[step - 1])
            settled.append(index)
    require(
        held and len(settled) == len(tokens), "missing freeze or settled presentation"
    )
    return {"settled": settled, "held": held}


def check(path):
    report = json.loads(path.read_text())
    require(
        report["passed"] and report["frame_sync"] and report["freeze_blocked"],
        "not a successful frame-synchronized trip",
    )
    if report["task_canvas_fixture"]:
        require(report["task_canvas_completed"], "missing shell receipt")
    timeline = check_timeline(report)
    layout = {}
    for sample in report["samples"]:
        check_png(path.parent, sample, layout)
    require(set(layout) == FAMILY, "missing window")
    if "appearance_report" in report:
        from native_eva_appearance import validate

        extra = path.parent / "appearance.json"
        require(
            report["appearance_report"] == extra.name and not extra.is_symlink(),
            "invalid appearance report path",
        )
        trip = json.loads(extra.read_text())
        require(trip["passed"], "appearance trip failed")
        validate(path.parent, report, trip)
        timeline["appearance_epochs"] = [
            event["appearance"]["epoch"] for event in trip["events"]
        ]
    return timeline


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    print(json.dumps(check(parser.parse_args().report)))
