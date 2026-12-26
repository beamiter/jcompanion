#!/usr/bin/env python3
"""Decode actual offline stage downloads with Playwright and Pillow."""

import argparse
import base64
import io
import shutil
from pathlib import Path

from PIL import Image, ImageChops
from playwright.sync_api import sync_playwright


def download(page, selector):
    with page.expect_download(timeout=90_000) as pending:
        page.click(selector)
    return pending.value.path().read_bytes()


def verify_animation(page, duration, repeat, whole=False):
    state = "() => [key, elapsed, playing]"
    before = page.evaluate(state)
    raw = download(page, "#program-export" if whole else "#animation")
    assert page.evaluate(state) == before, "export moved playback"
    rate, timeline = page.evaluate("""whole => {
        const order = whole ? program.map(({id}) => tracks.find(t =>
            t.key === id && t.skin === skin.value && t.mode === mode.value)) : [track];
        let offset = 0;
        const timeline = [];
        for (const clip of order) {
            for (const frame of clip.frames) {
                timeline.push([offset + frame[0], [frame[mini ? 3 : compact ? 2 : 1], high ? 0 : clip.bg]]);
            }
            offset += clip.frames.at(-1)[0];
        }
        return [rate, timeline];
    }""", whole)
    # Only consecutive holds of the same grid may share a delay.
    ends = [end for i, (end, grid) in enumerate(timeline)
            if i + 1 == len(timeline) or timeline[i + 1][1] != grid]
    with Image.open(io.BytesIO(raw)) as image:
        assert image.format == "PNG" and image.is_animated
        assert image.info["loop"] == repeat
        assert image.n_frames == len(ends)
        previous = None
        elapsed = 0
        for i, end in enumerate(ends):
            image.seek(i)
            # An independent seek must match every composited frame, including
            # old glyphs erased between two disjoint areas of motion.
            url = page.evaluate("""([whole, time]) => {
              const slider = whole ? programScrub : scrub;
              slider.value = time;
              slider.oninput();
              return snapshot().toDataURL();
            }""", [whole, ends[i - 1] if i else 0])
            with Image.open(io.BytesIO(base64.b64decode(url.split(",")[1]))) as still:
                assert image.size == still.size
                assert image.convert("RGBA").tobytes() == still.convert("RGBA").tobytes(), i
                current = still.convert("RGB")
            if previous is not None:
                bounds = ImageChops.difference(current, previous).getbbox()
                if bounds:
                    assert image.info["bbox"] == bounds, (i, image.info["bbox"], bounds)
                else:
                    x, y, right, bottom = image.info["bbox"]
                    assert (right - x, bottom - y) == (1, 1)
            previous = current
            elapsed += image.info["duration"]
            assert abs(elapsed - end / rate) < 0.01, (i, elapsed, end / rate)
        assert abs(elapsed - duration) < 0.01
        print(f"{image.n_frames} frames, {duration} ms, {len(raw)} bytes", flush=True)
    return raw


def verify(page):
    page.evaluate("scrub.value = 0; scrub.oninput()")
    assert download(page, "#save").decode() == page.locator("#art").text_content() + "\n"
    with Image.open(io.BytesIO(download(page, "#png"))) as image:
        assert image.format == "PNG" and not image.is_animated
        assert image.size == (1368, 1044)
        image.verify()
    page.click("#loop")
    verify_animation(page, 6000, 0)

    page.click("#loop")
    page.click("#story")
    page.click("#tiny")
    page.click("#contrast")
    page.select_option("#speed", "1.5")
    page.evaluate("scrub.value = 0; scrub.oninput()")
    verify_animation(page, 6000, 1)

    page.click("#show")
    page.click('#layout button[value="compact"]')
    page.click("#contrast")
    page.select_option("#skin", index=1)
    page.select_option("#speed", "0.5")
    page.click('#choices button[value="rain_shelter"]')
    page.evaluate("scrub.value = 0; scrub.oninput()")
    reference = verify_animation(page, 11200, 1)

    # Export from the last frame, then change the preview before the first
    # compression promise resolves. The saved clip must still be identical.
    with page.expect_download(timeout=90_000) as pending:
        page.evaluate("""() => {
          animation.click();
          contrast.click();
          loop.click();
          speed.value = '2';
          speed.onchange();
          skin.selectedIndex = 0;
          skin.onchange();
          el('layout').children[1].click();
          el('choices').querySelector('[value=paper_plane]').click();
        }""")
    assert pending.value.path().read_bytes() == reference, "preview changes affected export"

    # The program starts at the selected scene and wraps once. Export from
    # another scene, including the changing background and opaque margins.
    page.click('#layout button[value="compact"]')
    page.click("#contrast")
    page.select_option("#mode", "Calm")
    page.click('#choices button[value="moon_boat"]')
    page.click("#all")
    page.evaluate("programScrub.value = 10450; programScrub.oninput()")
    assert page.evaluate("key === 'snow_day' && elapsed === 4050 && !playing")
    verify_animation(page, 30250, 0, whole=True)

    # Custom order and subset, independent of active scene and loop state.
    page.click("#loop")
    page.click("#edit")
    for key in ("quiet", "snow_day", "paper_plane"):
        page.click(f"#catalog [value={key}]")
    page.click("#order li:nth-child(2) [value=up]")
    page.click("#begin")
    page.evaluate("programScrub.value = 11400; programScrub.oninput()")
    assert page.evaluate("key === 'paper_plane' && elapsed === 900 && !playing")
    assert page.evaluate("program.map(p => p.id)") == ["snow_day", "quiet", "paper_plane"]
    verify_animation(page, 8250, 1, whole=True)
    page.click("#edit")
    page.click("#clear-order")
    page.keyboard.press("Escape")
    assert page.evaluate("!editor.open && !playing && program.length === 3")

    unexpected = []
    page.on("download", lambda item: unexpected.append(item.suggested_filename))
    page.evaluate("""() => {
        programExport.click();
        el('daily').click();
        if (programExport.hidden || programExport.disabled || !animation.disabled)
            throw Error('lost program cancellation');
        programExport.click();
    }""")
    page.wait_for_function("!exporting && programExport.hidden")
    assert "取消" in page.locator("#export-message").text_content()
    page.click("#show")
    page.select_option("#mode", "Full")
    page.click('#layout button[value="wide"]')
    page.evaluate("animation.click(); animation.click()")
    page.wait_for_function("!exporting")
    assert "取消" in page.locator("#export-message").text_content()
    page.click("#animation")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("!exporting && animation.disabled")
    assert not unexpected

    page.emulate_media(reduced_motion="no-preference")
    page.wait_for_function("!mode.disabled")
    page.select_option("#mode", "Full")
    page.click("#edit")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("!editor.open && !program && !playing && el('edit').disabled")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("preview", type=Path)
    parser.add_argument("--browser", help="Chrome or Chromium executable")
    args = parser.parse_args()
    browser = shutil.which(args.browser) if args.browser else (
        shutil.which("google-chrome") or shutil.which("chromium")
    )
    if args.browser and not browser:
        parser.error("browser executable not found")
    with sync_playwright() as api:
        chromium = api.chromium.launch(executable_path=browser)
        try:
            page = chromium.new_page(viewport={"width": 1280, "height": 800}, reduced_motion="no-preference")
            page.set_content(args.preview.read_text(encoding="utf-8"))
            verify(page)
        finally:
            chromium.close()
