#!/usr/bin/env python3
"""Decode actual offline stage downloads with Playwright and Pillow."""

import argparse
import base64
import io
import json
import shutil
from pathlib import Path

from PIL import Image, ImageChops
from playwright.sync_api import sync_playwright


def download(page, selector):
    with page.expect_download(timeout=90_000) as pending:
        page.click(selector)
    return pending.value.path().read_bytes()


def verify_lineup(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.evaluate("""() => {
        window.sheetLabels = [];
        const write = CanvasRenderingContext2D.prototype.fillText;
        CanvasRenderingContext2D.prototype.fillText = function (text, ...args) {
            if (this.canvas.width === 3840) sheetLabels.push(text);
            return write.call(this, text, ...args);
        };
    }""")

    def check(cell, title):
        # Resolve the timeline independently for every skin, including held frames.
        state = "() => [key, elapsed, duration, skin.value, high, layout, mode.value, playing, lineup.open]"
        before = page.evaluate(state)
        assert before[-2:] == [False, True]
        names, pictures = page.evaluate("""cell => {
            sheetLabels.length = 0;
            return [skins, skins.map(name => {
                const clip = clips().find(t => t.skin === name && t.key === key && t.mode === track.mode);
                const frame = clip.frames.find(f => f[0] > elapsed) || clip.frames.at(-1);
                const indices = grids[frame[mini ? 3 : compact ? 2 : 1]];
                return drawGrid(document.createElement('canvas'), indices,
                    {cell, palette:palettes[+high], background:high ? '#000' : rgb(clip.bg)}).toDataURL();
            })];
        }""", cell)
        with page.expect_download() as pending:
            page.locator("#compare-png").press("Enter")
        assert page.evaluate(state) == before
        assert page.evaluate("document.activeElement === comparePNG && !comparePNG.hasAttribute('aria-disabled')")
        assert pending.value.suggested_filename == f"eva-8-skins-{before[0]}-{before[5]}-{before[1]}ms.png"
        labels = page.evaluate("sheetLabels")
        assert title in labels and labels.count("当前") == 1
        assert [text for text in labels if text in names] == names
        raw = pending.value.path().read_bytes()
        with Image.open(io.BytesIO(raw)) as sheet:
            assert sheet.format == "PNG" and not sheet.is_animated and len(pictures) == 8
            for i, url in enumerate(pictures):
                with Image.open(io.BytesIO(base64.b64decode(url.split(",")[1]))) as grid:
                    w, h = grid.size
                    assert sheet.size == (3840, 464 + 2*h) and w <= 912
                    x = 48 + i%4*944 + (912-w)//2
                    y = 168 + i//4*(h+140)
                    tile = sheet.crop((x, y, x+w, y+h))
                    assert tile.convert("RGBA").tobytes() == grid.convert("RGBA").tobytes(), names[i]
        return raw

    page.click('#layout [value="wide"]')
    page.click('#choices [value="moon_boat"]')
    page.click("#compare")
    # Tab to the final portrait and make sure the toolbar does not cover it.
    page.focus("#dismiss")
    for _ in range(8):
        page.keyboard.press("Tab")
    assert page.evaluate("""() => {
        const last = portraits.lastElementChild;
        return document.activeElement === last &&
            last.getBoundingClientRect().bottom <= portraits.getBoundingClientRect().bottom + 1;
    }""")
    page.evaluate("comparison.value = 3120; comparison.oninput()")
    paused = check(12, "月下泛舟")
    # Export the same instant during playback and immediately change the display.
    with page.expect_download() as pending:
        page.evaluate("""() => {
            el('compare-play').click();
            comparePNG.click();
            if (!playing || !lineup.open || elapsed !== 3120) throw Error('interrupted playback');
            comparison.value = 100;
            comparison.oninput();
            el('dismiss').click();
        }""")
    assert pending.value.path().read_bytes() == paused

    page.click("#motion")
    page.click("#compare")
    page.evaluate("comparison.value = duration-1; comparison.oninput()")
    assert page.evaluate("elapsed > track.frames.at(-1)[0]")
    check(20, "走动")
    page.click("#dismiss")
    page.click("#story")
    page.click('#stories [value="retry"]')
    page.click("#tiny")
    page.click("#contrast")
    page.select_option("#mode", "Static")
    page.click("#compare")
    page.evaluate("comparison.value = 4100; comparison.oninput()")
    check(70, "失败重试 · 重新运行")
    page.click("#dismiss")
    page.click("#daily")
    page.click('#layout [value="compact"]')
    page.click("#compare")
    assert page.evaluate("play.disabled && comparison.disabled")
    check(45, "运行中")
    page.click("#dismiss")
    page.click("#show")
    page.select_option("#mode", "Calm")
    page.click("#compare")
    page.evaluate("comparison.value = 840; comparison.oninput()")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("mode.disabled && !playing && comparison.disabled")
    check(19, "纸飞机")
    print("eight-skin PNG pixels, labels, keyboard, playback, held poses and static steps passed", flush=True)


def verify_animation(page, duration, repeat, whole=False, comparison=False, selection=None, collection=False,
                     picked=None):
    state = "() => [key, elapsed, playing, lineup.open, skin.value, layout, mode.value, high, rate, !!preview]"
    before = page.evaluate(state)
    selector = "#compare-animation" if comparison else "#program-export" if whole else "#animation"
    raw = download(page, "#favorite-export" if collection else "#cut-export" if selection else selector)
    assert page.evaluate(state) == before, "export moved playback"
    rate, timeline = page.evaluate("""([whole, comparison]) => {
        const column = mini ? 3 : compact ? 2 : 1;
        if (comparison) {
            // Sample the end of each interval, holding shorter clips at their last pose.
            const ends = new Set(tiles.flatMap(t => t.clip.frames.map(f => f[0])));
            for (const [ms] of track.steps || []) if (ms > 0) ends.add(ms);
            return [rate, [...ends].sort((a,b) => a-b).map(end => {
                const ids = tiles.map(({clip}) =>
                    (clip.frames.find(f => f[0] >= end) || clip.frames.at(-1))[column]);
                return [end, [ids, track.steps?.findLast(([at]) => at < end)?.[1]]];
            })];
        }
        const order = whole ? program.map(({id}) => tracks.find(t =>
            t.key === id && t.skin === skin.value && t.mode === mode.value)) : [track];
        let offset = 0;
        const timeline = [];
        for (const clip of order) {
            for (const frame of clip.frames) {
                timeline.push([offset + frame[0], [frame[column], high ? 0 : clip.bg]]);
            }
            offset += clip.frames.at(-1)[0];
        }
        return [rate, timeline];
    }""", [whole, comparison])
    source_times = {}
    if collection:
        # Build the expected timeline from the original frame tables. Keep
        # the source time for each frame, including overlapping favorites.
        joined = []
        offset = 0
        for i, favorite in enumerate(page.evaluate("currentProject().favorites")):
            if picked is not None and i not in picked:
                continue
            previous = 0
            for end, grid in timeline:
                left, right = max(previous, favorite["fromMs"]), min(end, favorite["untilMs"])
                if left < right:
                    source_times[offset] = left
                    offset += right - left
                    joined.append((offset, grid))
                previous = end
        timeline = joined
    # Only consecutive holds of the same grid may share a delay.
    ends = [end for i, (end, grid) in enumerate(timeline)
            if i + 1 == len(timeline) or timeline[i + 1][1] != grid]
    # Keep only actual presentation changes inside the range. Seek from
    # the original clock so a partial first frame is checked independently.
    first, last = selection or (0, ends[-1])
    ends = [end for end in ends if first < end < last] + [last]
    with Image.open(io.BytesIO(raw)) as image:
        assert image.format == "PNG" and image.is_animated
        assert image.info["loop"] == repeat
        assert image.n_frames == len(ends)
        if comparison:
            assert image.width == 1920 and image.height <= 1192
        previous = None
        elapsed = 0
        for i, end in enumerate(ends):
            image.seek(i)
            # An independent seek must match every composited frame, including
            # old glyphs erased between two disjoint areas of motion.
            time = ends[i - 1] if i else first
            url = page.evaluate("""([whole, sheet, time, first]) => {
              const slider = sheet ? comparison : whole && !preview ? programScrub : scrub;
              slider.value = preview ? time - first : time;
              slider.oninput();
              return (sheet ? lineupSnapshot(true) : snapshot()).toDataURL();
            }""", [whole, comparison, source_times.get(time, time), first])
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
            assert abs(elapsed - (end-first) / rate) < 0.01, (i, elapsed, (end-first) / rate)
        assert abs(elapsed - duration) < 0.01
        print(f"{image.n_frames} frames, {duration} ms, {len(raw)} bytes", flush=True)
    return raw


def verify_storyboard(page):
    page.evaluate("""() => {
        window.boardLabels = [];
        const write = CanvasRenderingContext2D.prototype.fillText;
        CanvasRenderingContext2D.prototype.fillText = function (text, ...args) {
            if (this.canvas.width >= 1056 && text.length > 1) boardLabels.push(text);
            return write.call(this, text, ...args);
        };
    }""")

    def check(times, labels, column, cell, ends=None):
        # Independently resolve the sample through the original clip tables
        # and compare every cell, including spaces and the background.
        expected = page.evaluate("""([times, column, cell, collection]) => {
            boardLabels.length = 0;
            const sources = program ? program.map(({id}) => tracks.find(clip =>
                clip.skin === skin.value && clip.mode === mode.value && clip.key === id)) : [track];
            return times.map((ms, i) => {
                const card = cutFrames.children[i];
                if (!collection && (cutNav.hidden || cutFrames.hidden || +card.value !== ms))
                    throw Error('missing navigation sample');
                for (const clip of sources) {
                    const frame = clip.frames.find(([end]) => ms < end);
                    if (frame) {
                        const rows = grids[frame[column]];
                        const style = {cell, palette:palettes[+high], background:high?'#000':rgb(clip.bg)};
                        if (!collection) {
                            const thumb = card.querySelector('canvas');
                            const ref = drawGrid(document.createElement('canvas'), rows, {
                                ...style, cell:thumb.width/(gridColumns(rows[0])+4), thumbnail:true
                            });
                            if (ref.toDataURL() !== thumb.toDataURL()) throw Error('wrong thumbnail at ' + ms);
                        }
                        return drawGrid(document.createElement('canvas'), rows, style).toDataURL();
                    }
                    ms -= clip.frames.at(-1)[0];
                }
                throw Error('sample past timeline');
            });
        }""", [times, column, cell, bool(ends)])
        if not ends:
            names = page.locator("#cut-frames button").evaluate_all("cards => cards.map(b => b.getAttribute('aria-label'))")
            assert len(names) == len(labels) and all(label in name for label, name in zip(labels, names))
        page.focus("#favorite-board" if ends else "#cut-board")
        state = "() => [currentProject(), preview, playing, cutHistory, cutIndex, favoriteHistory, favoriteIndex, art.textContent]"
        before = page.evaluate(state)
        with page.expect_download() as pending:
            page.keyboard.press("Enter")
        assert page.evaluate(state) == before
        assert page.evaluate("!document.activeElement.disabled && !document.activeElement.hasAttribute('aria-disabled')")
        name = pending.value.suggested_filename
        text = page.evaluate("boardLabels")
        assert [s for s in text if s in labels] == labels
        if ends:
            assert f"storyboard-favorites-{len(times)}-" in name
            assert all(f["name"] not in name + "".join(text) for f in before[0]["favorites"])
            offset = 0
            for i, (start, end) in enumerate(zip(times, ends)):
                assert text[5 + i*5:10 + i*5] == [
                    f"{i+1:02}", labels[i], f"连播 {offset/1000:.3f} s",
                    f"原片 {start/1000:.3f} – {end/1000:.3f} s", f"时长 {(end-start)/1000:.3f} s",
                ], text
                offset += end - start
            assert f"原速连播 {offset/1000:.3f} s" in text
        else:
            assert f"storyboard-{times[0]}-{times[-1]+1}ms-" in name
            assert [s for s in text if s.endswith(" s") and "–" not in s] == [f"{ms/1000:.3f} s" for ms in times]
        with Image.open(pending.value.path()) as sheet:
            assert sheet.format == "PNG" and not sheet.is_animated
            nrows = 1 if len(times) <= 3 else 2
            cols = (len(times) + nrows - 1) // nrows
            for i, url in enumerate(expected):
                with Image.open(io.BytesIO(base64.b64decode(url.split(",")[1]))) as grid:
                    w, h = grid.size
                    pitch = h + (200 if ends else 142)
                    assert sheet.size == (102 + cols*954, 286 + nrows*pitch)
                    row, col = divmod(i, cols)
                    skip = max(0, (row+1)*cols - len(times))
                    x = 72 + col*954 + skip*477 + (912-w)//2
                    y = 256 + row*pitch
                    crop = sheet.crop((x, y, x+w, y+h))
                    assert crop.convert("RGBA").tobytes() == grid.convert("RGBA").tobytes(), times[i]

    page.select_option("#skin", "像素小狐狸")
    page.select_option("#mode", "Calm")
    page.select_option("#speed", "2")
    page.click('#choices [value="moon_boat"]')
    page.click("#all")
    page.click("#cut summary")
    page.fill("#cut-start", "4.000")
    page.fill("#cut-end", "9.600")
    page.evaluate("programScrub.value=13000; programScrub.oninput()")
    page.focus("#cut-nav-toggle")
    edits = "() => [cutStart.value, cutEnd.value, cutHistory, cutIndex, rate, loop.ariaPressed]"
    before = page.evaluate(edits)
    for key, at in [("Tab", 4000), ("End", 9599), ("ArrowLeft", 8479),
                    ("Home", 4000), ("ArrowRight", 5120)]:
        page.keyboard.press(key)
        assert page.evaluate("at => +document.activeElement.value === at && +programScrub.value === 13000", at)
    page.keyboard.press("Enter")
    assert page.evaluate("!playing && key === 'moon_boat' && elapsed === 5120 && document.activeElement === stage")
    page.click("#cut-preview")
    page.keyboard.press("End")
    check([4000, 5120, 6240, 7359, 8479, 9599], ["月下泛舟"]*3 + ["初雪"]*3, 1, 12)
    page.tap("#favorite-toggle")
    page.fill("#favorite-name", "private-alias")
    page.tap("#favorite-save")
    check([4000], ["月下泛舟"], 1, 12, [9600])
    page.locator('#cut-frames [value="7359"]').press("Space")
    assert page.evaluate("""!playing && !preview.ended && key === 'snow_day' && elapsed === 959 &&
        +scrub.value === 3359 && cutFrames.querySelector('[aria-current=time]').value === '7359'""")
    page.keyboard.press("Escape")
    assert page.evaluate("!preview && !playing && key === 'moon_boat' && elapsed === 5120")
    assert page.evaluate(edits) == before
    page.evaluate("scrub.value=0; scrub.oninput(); window.CompressionStream=undefined")
    page.set_viewport_size({"width": 320, "height": 568})
    page.click('#layout [value="compact"]')
    page.click("#contrast")
    page.fill("#cut-start", "6.399")
    page.fill("#cut-end", "6.400")
    assert page.evaluate("cutExport.disabled && !cutBoard.disabled && el('cut').scrollWidth === el('cut').clientWidth")
    check([6399], ["月下泛舟"], 2, 19)
    page.select_option("#cut-step", "1")
    page.tap("#cut-right")
    assert page.evaluate("cutStart.value === '6.400' && cutEnd.value === '6.401' && elapsed === 0")
    check([6400], ["初雪"], 2, 19)
    page.tap("#favorite-save")
    page.tap("#favorite-manage")
    page.tap("#favorite-list li:last-child .up")
    assert page.evaluate("favoriteExport.disabled && !favoriteBoard.disabled && rate === 2")
    check([6400, 4000], ["初雪", "月下泛舟"], 2, 19, [6401, 9600])
    page.tap("#favorite-undo")
    page.tap("#favorite-manage")
    page.locator("#cut-band").press("ArrowLeft")
    page.fill("#cut-end", "6.404")
    check([6399, 6400, 6401, 6402, 6403], ["月下泛舟"] + ["初雪"]*4, 2, 19)
    page.evaluate("""() => {
        for (let i = 0; i < 6; i++) {
            editCut(seconds(6394+i), seconds(6395+i));
            favoriteSave.click();
        }
    }""")
    page.tap("#cut-clear")
    assert page.evaluate("cutBoard.disabled && favoriteExport.disabled && !favoriteBoard.disabled")
    check([4000, 6400, *range(6394, 6400)], ["月下泛舟", "初雪"] + ["月下泛舟"]*6,
          2, 19, [9600, 6401, *range(6395, 6401)])
    page.tap("#favorite-pick")
    page.tap("#favorite-list li:last-child button:first-child")
    page.locator("#favorite-list li:nth-child(2) button:first-child").press("Space")
    check([6400, 6399], ["初雪", "月下泛舟"], 2, 19, [6401, 6400])
    # Keep two one-millisecond ranges in list order. The first begins on a
    # scene boundary, so the saved position is zero inside the second scene.
    state = "() => [currentProject(), cutHistory, cutIndex, favoriteHistory, favoriteIndex, favoriteSequence()]"
    before = page.evaluate(state)
    with page.expect_download() as pending:
        page.locator("#favorite-project").press("Enter")
    assert pending.value.suggested_filename == "eva-selected-project.json"
    copy = pending.value.path().read_bytes()
    source = before[0]
    expected = {**source, "key": "snow_day", "positionMs": 0, "fromMs": 6400, "untilMs": 6401,
                "favorites": [source["favorites"][1], source["favorites"][-1]]}
    assert json.loads(copy) == expected and b"private-alias" not in copy
    assert page.evaluate(state) == before
    page.click("#projects")
    assert json.loads(download(page, "#save-project")) == source
    page.click("#cancel-project")
    page.tap("#favorite-pick")
    for _ in range(7):
        page.tap("#cut-undo")
    print("favorite sheet order, private labels, source and playback clocks and PNG pixels passed", flush=True)
    page.tap("#play")
    page.tap('#cut-frames [value="6400"] canvas')
    assert page.evaluate("""!playing && key === 'snow_day' && elapsed === 0 && +programScrub.value === 6400 &&
        stage.getBoundingClientRect().top >= -1 && stage.getBoundingClientRect().bottom <= innerHeight+1""")
    page.click("#story")
    page.click("#tiny")
    page.click('#stories [value="retry"]')
    page.evaluate("scrub.value=300; scrub.oninput()")
    page.fill("#cut-start", "1.600")
    page.fill("#cut-end", "4.300")
    check([1600, 2140, 2680, 3219, 3759, 4299],
          ["失败重试 · 任务运行中"] + ["失败重试 · 任务失败"]*4 + ["失败重试 · 重新运行"], 3, 70)
    page.click("#projects")
    page.locator("#project-file").set_input_files(
        {"name": "copy.json", "mimeType": "application/json", "buffer": copy})
    page.wait_for_selector("#project-preview")
    assert "private-alias" not in page.inner_text("#project-favorites")
    page.click("#apply-project")
    assert page.evaluate("currentProject()") == expected
    assert page.evaluate("""!playing && !preview && !favoritePicks && favoriteProject.hidden &&
        +programScrub.value === 6400 && !favoriteBody.hidden && cutUndo.disabled && favoriteUndo.disabled""")
    page.tap("#favorite-list li:first-child button:last-child")
    assert page.evaluate("favorites.length") == 1
    page.tap("#favorite-undo")
    assert page.evaluate("currentProject()") == expected
    page.tap("#favorite-pick")
    page.tap("#favorite-all")
    assert page.evaluate("!favoriteProject.disabled")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("mode.disabled && cutBoard.disabled && cutNav.hidden && !cutFrames.childElementCount && !playing")
    assert page.evaluate("favoriteProject.hidden && favoriteProject.disabled && !favoritePicks")
    print("selected project round trip, boundary, list order, independent edits and full save passed", flush=True)
    print("storyboard keyboard, touch, cross-scene preview, thumbnails and exact PNG pixels passed", flush=True)


def verify_cut_shift(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.click('#choices [value="moon_boat"]')
    page.click("#all")
    page.click("#cut summary")
    page.fill("#cut-start", "4.357")
    page.fill("#cut-end", "8.071")
    page.click("#cut-preview")
    page.keyboard.press("Home")
    band = page.get_by_role("slider", name="平移选段")
    band.scroll_into_view_if_needed()
    thumb = band.locator("i").bounding_box()
    x, y = thumb["x"] + 2, thumb["y"] + 8
    snapshot = "() => [currentProject(), preview, cutHistory, cutIndex, cutBand.ariaValueNow]"
    before = page.evaluate(snapshot)
    for cancel in (True, False):
        page.mouse.move(x, y)
        page.mouse.down()
        assert page.evaluate("+cutBand.ariaValueNow === 4357")
        page.mouse.move(x + 50, y, steps=6)
        # Only the tentative range moves. No seeking or thumbnail rebuild.
        assert page.evaluate("""+cutBand.ariaValueNow > 8071 && preview && !playing && elapsed === 4357 &&
            cutStart.value === '4.357' && cutFrames.firstElementChild.value === '4357'""")
        if cancel:
            page.keyboard.press("Escape")
        page.mouse.up()
        if cancel:
            assert page.evaluate(snapshot) == before
    assert page.evaluate("""!preview && !playing && elapsed === 4357 && currentProject().fromMs > 8071 &&
        currentProject().untilMs - currentProject().fromMs === 3714 &&
        +cutFrames.firstElementChild.value === currentProject().fromMs""")
    page.click("#cut-undo")
    assert page.evaluate("currentProject().fromMs === 4357 && currentProject().untilMs === 8071")
    page.tap("#cut-band", position={"x": 1, "y": 18})
    assert page.evaluate("cutLeft.disabled && cutEnd.value === '3.714' && cutRedo.disabled")
    page.select_option("#cut-step", "10")
    band.press("ArrowRight")
    assert page.evaluate("cutStart.value === '0.010' && cutEnd.value === '3.724'")
    page.select_option("#cut-step", "1000")
    page.tap("#cut-right")
    assert page.evaluate("cutStart.value === '1.010' && cutEnd.value === '4.724'")
    page.fill("#cut-start", "0")
    page.fill("#cut-end", "")
    assert page.evaluate("cutLeft.disabled && cutRight.disabled && cutStep.disabled && cutBand.tabIndex < 0")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("mode.disabled && el('cut-shift').hidden && cutUndo.disabled")
    print("selection drag, cancellation, boundaries, keyboard and touch nudges passed", flush=True)


def verify_favorite_order(page):
    saved = page.evaluate("currentProject()")
    reversed_list = {**saved, "favorites": saved["favorites"][::-1]}
    assert page.evaluate("favoriteUndo.disabled && favoriteRedo.disabled && !arrangingFavorites")
    page.tap("#favorite-manage")
    assert page.evaluate("favoriteSort.disabled && favoriteList.querySelectorAll('canvas').length === 2")
    page.tap("#favorite-list li:last-child .up")
    assert page.evaluate("currentProject()") == reversed_list
    assert page.evaluate("document.activeElement === favoriteList.firstElementChild.firstElementChild")
    page.keyboard.press("Alt+ArrowDown")
    assert page.evaluate("currentProject()") == saved
    page.keyboard.press("Control+z")
    assert page.evaluate("currentProject()") == reversed_list
    page.keyboard.press("Control+Shift+z")
    assert page.evaluate("currentProject()") == saved
    page.keyboard.press("Alt+ArrowUp")
    assert page.evaluate("currentProject()") == reversed_list
    page.tap("#favorite-sort")
    assert page.evaluate("currentProject()") == saved
    page.tap("#favorite-undo")
    assert page.evaluate("currentProject()") == reversed_list
    assert page.evaluate("cutUndo.disabled && cutRedo.disabled && el('cut').scrollWidth === el('cut').clientWidth")
    page.click("#projects")
    raw = download(page, "#save-project")
    assert json.loads(raw) == reversed_list
    page.click("#cancel-project")
    print("favorite order touch, keyboard, separate history, source sort and project order passed", flush=True)


def verify_collection(page):
    # Two overlapping, cross-scene favorites restored with no active marks.
    verify_favorite_order(page)
    before = page.evaluate("currentProject()")
    page.tap("#favorite-play")
    page.keyboard.press("Home")
    assert page.evaluate("""!playing && +scrub.max === 7428 && +programScrub.value === 4457 &&
        favoriteName.disabled && cutPreview.disabled && !favoriteExport.disabled && favoriteUndo.disabled""")
    page.tap("#favorite-next")
    assert page.evaluate("!playing && +scrub.value === 3714 && +programScrub.value === 4357")
    page.select_option("#favorite-part", index=0)
    assert page.evaluate("+scrub.value === 0 && el('favorite-prev').disabled")
    page.tap("#favorite-list li:last-child button:first-child")
    assert page.evaluate("preview.index === 1 && !playing && document.activeElement === stage")
    page.keyboard.press("End")
    assert page.evaluate("preview.ended && +programScrub.value === 8070 && +scrub.value === 7428")
    page.keyboard.press("Escape")
    assert page.evaluate("!preview && !playing && cutUndo.disabled && cutRedo.disabled")
    assert page.evaluate("currentProject()") == before
    page.select_option("#speed", "1.5")
    page.click("#loop")
    raw = verify_animation(page, 4952, 0, whole=True, collection=True)
    page.tap("#favorite-manage")
    page.locator("#favorite-pick").press("Enter")
    page.tap("#favorite-list li:last-child button:first-child")
    assert page.evaluate("favoriteSequence().length === 1 && favoriteSequence()[0].from === 4357")
    page.evaluate("favoriteExport.click(); favoritePause.click()")
    assert page.evaluate("""exporting.paused && favoriteDuration.getAttribute('aria-busy') === 'true' &&
        favoritePick.disabled && favoriteAll.disabled && favoriteProject.disabled &&
        favoriteNone.disabled && [...favoriteList.children].every(row => row.firstElementChild.disabled)""")
    page.tap("#favorite-export")
    page.wait_for_function("!exporting && !favoritePick.disabled")
    assert page.evaluate("favoriteDuration.getAttribute('aria-busy') === 'false'")
    verify_animation(page, 2476, 0, whole=True, collection=True, picked={1})
    assert page.evaluate("favoriteDuration.getAttribute('aria-busy') === 'false'")
    assert page.evaluate("currentProject().favorites") == before["favorites"]
    page.tap("#favorite-pick")
    page.tap("#favorite-manage")
    with page.expect_download(timeout=90_000) as pending:
        page.evaluate("favoriteExport.click(); favoritePause.click()")
        assert page.evaluate("!!exporting.paused && !favoritePause.hidden && projects.disabled && cutBoard.disabled && favoriteBoard.disabled")
        # Reordering while the encoder is paused affects only future exports.
        page.tap("#favorite-sort")
        assert page.evaluate("favorites[0].fromMs === 4357 && !!exporting.paused && favoriteRedo.disabled")
        page.select_option("#speed", "1")
        page.click("#loop")
        page.tap("#favorite-pause")
    assert "favorites-2" in pending.value.suggested_filename
    assert pending.value.path().read_bytes() == raw
    page.tap("#favorite-manage")
    print("favorite sequence touch, bookmark, APNG pixels, timing and pause/resume passed", flush=True)


def verify_favorites(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.click('#choices [value="moon_boat"]')
    page.click("#all")
    page.click("#cut summary")
    page.tap("#favorite-toggle")
    assert page.evaluate("favoriteName.disabled && favoriteSave.disabled")
    page.fill("#cut-start", "4.357")
    page.fill("#cut-end", "8.071")
    label = "<b>初雪 & 月光</b>"
    page.fill("#favorite-name", label)
    page.keyboard.press("Enter")
    page.tap("#cut-right")
    page.tap("#favorite-save")
    assert page.evaluate("favorites.length === 2 && favorites[1].name === '选段 1' && favoriteSave.disabled")
    page.fill("#favorite-name", label)
    assert page.evaluate("favoriteSave.disabled && favoriteStatus.textContent.includes('已用')")
    page.fill("#favorite-name", "  雪夜 🌙  ")
    page.get_by_role("button", name="重命名").tap()
    expected = [{"name": label, "fromMs": 4357, "untilMs": 8071},
                {"name": "雪夜 🌙", "fromMs": 4457, "untilMs": 8171}]
    assert page.evaluate("favorites") == expected
    assert page.evaluate("el('cut').scrollWidth === el('cut').clientWidth")
    page.click("#cut-preview")
    page.keyboard.press("End")
    page.tap("#favorite-list li:first-child button:first-child")
    assert page.evaluate("""!preview && !playing && key === 'snow_day' && +programScrub.value === 8170 &&
        cutStart.value === '4.357' && cutEnd.value === '8.071' && cutFrames.firstElementChild.value === '4357'""")
    page.click("#cut-undo")
    assert page.evaluate("cutStart.value === '4.457' && cutEnd.value === '8.171' && +programScrub.value === 8170")
    page.click("#cut-redo")
    assert page.evaluate("cutStart.value === '4.357' && cutEnd.value === '8.071'")
    page.fill("#favorite-name", "未提交")
    page.click("#cut-clear")
    page.click("#projects")
    raw = download(page, "#save-project")
    saved = json.loads(raw)
    assert saved["format"] == "eva-project/v2" and saved["favorites"] == expected
    assert saved["fromMs"] is None and saved["untilMs"] is None and "未提交" not in raw.decode()
    page.click("#cancel-project")
    page.click("#daily")
    page.click("#projects")
    page.locator("#project-file").set_input_files(
        {"name": "clips.json", "mimeType": "application/json", "buffer": raw})
    page.wait_for_selector("#project-preview")
    assert label in page.inner_text("#project-favorites") and not page.locator("#project-favorites b").count()
    page.click("#apply-project")
    assert page.evaluate("currentProject()") == saved
    assert page.evaluate("""el('cut').open && !favoriteBody.hidden && cutUndo.disabled &&
        cutPreview.disabled && !playing && !favoriteName.value && !favoriteList.querySelector('b')""")
    verify_collection(page)
    page.get_by_role("button", name="恢复选段 雪夜 🌙", exact=False).press("Enter")
    page.tap("#favorite-list li:last-child button:last-child")
    assert page.evaluate("favorites.length === 1 && cutStart.value === '4.457' && cutEnd.value === '8.171'")
    page.click("#cut-undo")
    assert page.evaluate("cutClear.disabled && favorites.length === 1 && !cutRedo.disabled")
    page.tap("#favorite-list li button:last-child")
    assert page.evaluate("""currentProject().format === 'eva-project/v1' && !('favorites' in currentProject()) &&
        document.activeElement === favoriteToggle && !cutRedo.disabled""")
    page.tap("#favorite-undo")
    assert page.evaluate("favorites.length === 1 && !favoriteRedo.disabled && !cutRedo.disabled")
    page.tap("#favorite-list li button:first-child")
    page.evaluate("""() => {
        for (let i = 0; i < 53; i++) {
            favoriteName.value = 'name ' + i;
            favoriteName.oninput();
            favoriteSave.click();
        }
    }""")
    assert page.evaluate("""favoriteHistory.length === 51 && favoriteHistory[0][0].name === 'name 2' &&
        favorites[0].name === 'name 52' && favoriteRedo.disabled""")
    page.tap("#favorite-undo")
    assert page.evaluate("favorites[0].name === 'name 51' && !favoriteRedo.disabled")
    print("favorites touch, keyboard, names, cross-scene preview, undo, project and safe text passed", flush=True)


def verify_selection(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.click("#cut summary")
    page.click("#mark-start")
    assert page.evaluate("!playing && +scrub.value === Math.round(cutStart.valueAsNumber*1000)")
    page.click("#cut-clear")
    # Several real keystrokes in a field form one edit. The stage shortcut
    # must not intercept native undo in a number input.
    page.locator("#cut-start").press_sequentially("0.123")
    page.keyboard.press("Enter")
    page.locator("#cut-end").press_sequentially("2.718")
    page.keyboard.press("Tab")
    page.click("#cut-undo")
    assert page.evaluate("cutStart.value === '0.123' && !cutEnd.value && !cutRedo.disabled")
    page.focus("#screen")
    page.keyboard.press("Control+z")
    assert page.evaluate("!cutStart.value && !cutEnd.value && document.activeElement === stage")
    page.keyboard.press("Control+Shift+z")
    page.keyboard.press("Control+y")
    assert page.evaluate("cutStart.value === '0.123' && cutEnd.value === '2.718' && cutRedo.disabled")
    page.focus("#cut-start")
    page.keyboard.press("Control+z")
    assert page.evaluate("document.activeElement === cutStart && cutEnd.value === '2.718'")
    page.fill("#cut-start", "0.123")
    page.click("#cut-clear")
    page.click("#cut-undo")
    assert page.evaluate("cutStart.value === '0.123' && cutEnd.value === '2.718'")
    page.click("#cut-redo")
    assert page.evaluate("cutClear.disabled && cutRedo.disabled")
    for start, end in [("-1", "1"), ("1.0001", "2"), ("1", "6.001"), ("1", "1"), ("3", "2")]:
        page.fill("#cut-start", start)
        page.fill("#cut-end", end)
        assert page.evaluate("cutExport.disabled && cutPreview.disabled && !animation.disabled && !cutClear.disabled")
    page.fill("#cut-start", "0.017")
    page.fill("#cut-end", "0.481")
    page.select_option("#speed", "1.5")
    page.click("#loop")
    page.locator("#cut-preview").press("Enter")
    page.keyboard.press("End")
    assert page.evaluate("!playing && elapsed === 480 && +scrub.value === 464")
    verify_animation(page, 464/1.5, 0, selection=(17, 481))
    page.click("#exit-preview")

    def mark(start, end):
        for ms, button in [(start, "#mark-start"), (end, "#mark-end")]:
            page.evaluate("""ms => {
                const slider = program ? programScrub : scrub;
                slider.value = ms;
                slider.oninput();
            }""", ms)
            page.locator(button).press("Enter")
        assert page.evaluate("!playing && !cutExport.disabled")

    page.click("#story")
    assert page.evaluate("cutClear.disabled && cutExport.disabled")
    page.click("#tiny")
    page.click("#contrast")
    page.click('#stories [value="retry"]')
    page.select_option("#speed", "2")
    page.click("#loop")
    mark(1799, 4131)
    page.click("#cut-preview")
    page.keyboard.press("Home")
    assert page.evaluate("!playing && elapsed === 1799 && +scrub.value === 0")
    verify_animation(page, 1166, 1, selection=(1799, 4131))

    page.click("#motion")
    page.select_option("#skin", index=6)
    page.select_option("#speed", "0.5")
    page.click('#layout [value="compact"]')
    mark(19, 1941)
    verify_animation(page, 3844, 1, selection=(19, 1941))
    page.click("#cut-preview")
    page.keyboard.press("End")
    page.select_option("#skin", index=0)
    assert page.evaluate("!preview && !playing && cutPreview.disabled && elapsed === duration && cutUndo.disabled && cutRedo.disabled")

    page.click("#show")
    page.click("#contrast")
    page.select_option("#speed", "1")
    page.click('#layout [value="wide"]')
    page.click('#choices [value="moon_boat"]')
    page.click("#all")
    # Let the real clock run to a cut one millisecond into the next scene.
    mark(6200, 6401)
    page.click("#cut-preview")
    page.wait_for_function("preview?.ended && !playing", timeout=5000)
    assert page.evaluate("key === 'snow_day' && +programScrub.value === 6400 && elapsed === 0")
    page.keyboard.press("Escape")
    assert page.evaluate("!preview && !playing && elapsed === 1 && +programScrub.value === 6401")
    mark(4357, 8071)
    assert page.evaluate("key === 'snow_day' && elapsed === 1671 && !programExport.disabled")
    page.click("#cut-preview")
    page.keyboard.press("Home")
    assert page.evaluate("preview && !playing && key === 'moon_boat' && elapsed === 4357")
    raw = verify_animation(page, 3714, 1, whole=True, selection=(4357, 8071))
    page.click("#exit-preview")
    assert page.evaluate("!preview && !playing && key === 'snow_day' && elapsed === 1671")

    # Capture the range before the first asynchronous write. A source
    # change clears the editor, but must not change a paused export.
    with page.expect_download(timeout=90_000) as pending:
        page.evaluate("cutExport.click(); cutPause.click()")
        assert page.evaluate("!!exporting.paused && !cutPause.hidden && el('cut').scrollWidth === el('cut').clientWidth")
        assert page.evaluate("projects.disabled && cutBoard.disabled && !project.open")
        page.click("#cut-frames button:first-child")
        assert page.evaluate("!!exporting.paused && !playing && +programScrub.value === 4357")
        page.click("#cut-left")
        assert page.evaluate("!!exporting.paused && cutStart.value === '4.257' && cutEnd.value === '7.971'")
        page.click("#cut-undo")
        page.click("#cut-undo")
        assert page.evaluate("!!exporting.paused && cutEnd.value === '6.401' && !cutRedo.disabled")
        page.click("#daily")
        page.click("#contrast")
        assert page.evaluate("cutClear.disabled && !cutExport.disabled")
        page.locator("#cut-pause").press("Enter")
    assert "4357-8071ms" in pending.value.suggested_filename
    assert pending.value.path().read_bytes() == raw

    page.click("#show")
    mark(251, 3901)
    unexpected = []
    page.on("download", lambda item: unexpected.append(item.suggested_filename))
    page.evaluate("cutExport.click(); cutPause.click(); cutExport.click()")
    page.wait_for_function("!exporting && !cutExport.disabled")
    assert page.evaluate("!projects.disabled")
    assert "取消" in page.locator("#export-message").inner_text()
    assert "取消" in page.locator("#cut-message").inner_text()
    page.evaluate("cutPreview.click(); cutExport.click(); cutPause.click()")
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("!exporting && !preview && mode.disabled && cutPreview.disabled && cutExport.disabled && cutClear.disabled")
    assert not unexpected
    print("cut previews, partial frame timing, multi-scene seek, settings, pause and cancellation passed", flush=True)


def verify_lineup_animation(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.click("#loop")
    page.click('#layout [value="wide"]')
    page.select_option("#skin", index=6)
    page.click('#choices [value="moon_boat"]')
    # A main-player selection does not shorten the comparison.
    page.click("#cut summary")
    page.fill("#cut-end", "3.2")
    assert page.evaluate("!cutExport.disabled")
    page.click("#compare")
    page.evaluate("comparison.value = 3120; comparison.oninput()")
    reference = verify_animation(page, 6400, 0, comparison=True)

    # Stop the encoder immediately, then change the scene, settings, and
    # layout while paused. Resume from the main player after closing the dialog.
    def pause():
        page.evaluate("compareAnimation.click(); comparePause.click()")
        assert page.evaluate("!!exporting.paused && comparePause.textContent === '继续导出'")
        assert page.evaluate("lineup.scrollWidth <= lineup.clientWidth && !compareAnimation.disabled")
        assert page.evaluate("compareAnimation.textContent === '取消导出' && !pauseExport.hidden")
        return page.locator("#compare-status").inner_text()

    with page.expect_download(timeout=90_000) as pending:
        progress = pause()
        page.locator("#compare-play").press("ArrowRight")
        assert progress == page.locator("#compare-status").inner_text()
        page.locator("#portraits button").first.click()
        page.click("#loop")
        page.click("#contrast")
        page.click("#motion")
        page.select_option("#speed", "1.5")
        page.click('#layout [value="compact"]')
        assert page.locator("#export-message").inner_text() == progress
        page.locator("#pause-export").press("Enter")
    assert pending.value.suggested_filename == "eva-8-skins-moon_boat-wide-1x-animated.png"
    assert pending.value.path().read_bytes() == reference

    # Night continues after the selected skin has finished walking.
    page.click("#compare")
    page.evaluate("comparison.value = duration-1; comparison.oninput()")
    assert page.evaluate("elapsed > track.frames.at(-1)[0] && duration === 2040")
    verify_animation(page, 1360, 1, comparison=True)
    page.click("#dismiss")
    page.click("#story")
    page.click("#tiny")
    page.click('#stories [value="retry"]')
    page.select_option("#speed", "2")
    page.click("#compare")
    page.evaluate("comparison.value = 4100; comparison.oninput()")
    verify_animation(page, 4500, 1, comparison=True)
    unexpected = []
    page.on("download", lambda item: unexpected.append(item.suggested_filename))
    pause()
    page.locator("#compare-animation").press("Enter")
    page.wait_for_function("!exporting && !comparePNG.hidden")
    assert "取消" in page.locator("#compare-status").inner_text()
    pause()
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("!exporting && mode.disabled && compareAnimation.disabled")
    assert "取消" in page.locator("#compare-status").inner_text()
    assert page.evaluate("!comparePNG.hidden && !comparePNG.disabled && !playing")
    assert not unexpected
    print("eight-skin APNG timing, pixels, pause/resume, cancellation and reduced motion passed", flush=True)


def verify_playlist(page):
    # Save an uncommitted selection, then read that download back through
    # the real file chooser. Playback stays paused until Start.
    scenes = ["snow_day", "quiet", "paper_plane"]
    raw = download(page, "#save-order")
    assert len(raw) < 4096 and json.loads(raw) == ["eva-playlist/v1", scenes]
    page.click("#clear-order")
    page.click("#catalog [value=happy]")
    state = "() => [draft, playlist, key, elapsed, playing, program, track.skin, track.mode, rate]"
    before = page.evaluate(state)
    assert before[:2] == [["happy"], []] and not before[4]

    def upload(data, name="show.json", mime="application/json"):
        with page.expect_file_chooser() as picker:
            page.click("#open-order")
        picker.value.set_files({"name": name, "mimeType": mime, "buffer": data})
        page.wait_for_function("!fileStatus.textContent.includes('正在读取')")
        assert page.locator("#order-file").input_value() == ""

    for invalid in [
        (raw, "show.txt"),
        (raw, "show.json", "text/html"),
        (b"",),
        (raw.ljust(4097),),
        (b"\xff",),
        (b"{",),
        (b'{"scenes":["happy"]}',),
        (b'["eva-playlist/v2",["quiet"]]',),
        (b'["eva-playlist/v1",["quiet"],{}]',),
        (b'["eva-playlist/v1",[]]',),
        (json.dumps(["eva-playlist/v1", ["happy"] * 13]).encode(),),
        (b'["eva-playlist/v1","happy"]',),
        (b'["eva-playlist/v1",[["quiet"]]]',),
        (b'["eva-playlist/v1",["quiet","quiet"]]',),
        (b'["eva-playlist/v1",["constructor"]]',),
        (b'["eva-playlist/v1",["unknown"]]',),
    ]:
        upload(*invalid)
        assert page.evaluate("fileStatus.classList.contains('error') && !el('begin').disabled")
        assert page.evaluate(state) == before, invalid[0][:64]

    # A slow disk must not replace edits made after the import began.
    page.evaluate("""() => {
      const file = new File(['[]'], 'slow.json', {type:'application/json'});
      file.arrayBuffer = () => new Promise(resolve => {
        window.finishRead = () => resolve(new TextEncoder().encode('["eva-playlist/v1",["quiet"]]'));
      });
      const transfer = new DataTransfer();
      transfer.items.add(file);
      orderFile.files = transfer.files;
      window.pendingRead = orderFile.onchange();
    }""")
    page.click("#catalog [value=angry]")
    page.evaluate("finishRead(); pendingRead")
    assert page.evaluate("draft.join() === 'happy,angry'")
    for args in [(raw.ljust(4096), "show.JSON", ""), (raw,)]:
        upload(*args)
        assert page.evaluate("!fileStatus.classList.contains('error') && !el('begin').disabled")
        assert page.evaluate(state) == [scenes, *before[1:]]
    print("playlist round trip, invalid files and delayed reads passed", flush=True)


def verify_projects(page):
    page.set_viewport_size({"width": 320, "height": 568})
    page.select_option("#mode", "Calm")
    page.select_option("#skin", index=6)
    page.select_option("#speed", "1.5")
    page.click("#contrast")
    page.click("#loop")
    page.click('#layout [value="compact"]')
    page.click("#edit")
    scenes = ["moon_boat", "quiet", "snow_day"]
    for scene in scenes:
        page.click(f"#catalog [value={scene}]")
    page.click("#begin")
    page.click("#cut summary")
    page.fill("#cut-start", "4.357")
    page.fill("#cut-end", "8.071")
    page.click("#cut-preview")
    page.keyboard.press("End")
    frame = page.text_content("#art")
    page.click("#projects")
    raw = download(page, "#save-project")
    saved = json.loads(raw)
    assert saved["scenes"] == saved["playlist"] == scenes and saved["key"] == "quiet"
    assert (saved["positionMs"], saved["fromMs"], saved["untilMs"]) == (1670, 4357, 8071)
    assert saved["loop"] and saved["speed"] == 1.5 and saved["mode"] == "Calm"
    assert len(raw) < 4096 and saved["format"] == "eva-project/v1"
    page.keyboard.press("Escape")
    assert page.evaluate("!project.open && !!preview && !playing && preview.ended")
    page.click("#story")
    page.click("#tiny")
    page.select_option("#mode", "Full")
    page.select_option("#speed", "1")
    page.select_option("#skin", index=1)
    page.click("#loop")
    page.click("#contrast")
    page.click("#projects")
    state = "() => [currentProject(), playing, preview, art.textContent]"
    before = page.evaluate(state)

    def upload(data, name="project.json", mime="application/json", picker=False):
        payload = {"name": name, "mimeType": mime, "buffer": data}
        if picker:
            with page.expect_file_chooser() as choose:
                page.click("#open-project")
            choose.value.set_files(payload)
        else:
            page.locator("#project-file").set_input_files(payload)
        page.wait_for_function("!projectStatus.textContent.includes('正在读取')")
        assert page.locator("#project-file").input_value() == ""

    upload(raw, picker=True)
    assert page.evaluate("!applyProject.disabled && !el('project-preview').hidden")
    assert page.evaluate("""() => {
        const area = el('project-body');
        return project.scrollWidth === project.clientWidth && area.scrollWidth === area.clientWidth &&
            applyProject.getBoundingClientRect().bottom <= project.getBoundingClientRect().bottom && !playing;
    }""")
    assert "静坐" in page.inner_text("#project-clip") and "8.071" in page.inner_text("#project-cut")
    assert page.evaluate(state) == before
    invalid_files = [
        (raw, "project.txt"), (raw, "project.json", "text/html"), (b"",), (b"\xff",),
        (b"{",), (raw.ljust(4097),), (b'["eva-playlist/v1",["quiet"]]',),
    ]
    favorite = {"name": "片段", "fromMs": 4357, "untilMs": 8071}
    invalid_files.append((json.dumps({**saved, "favorites": [favorite]}).encode(),))
    for items in [
        None, [], {}, [None], [{**favorite, "extra": 1}], [{**favorite, "name": ""}],
        [{**favorite, "name": "x"*25}], [{**favorite, "name": "ab\u202ecd"}],
        [{**favorite, "name": "a\nb"}], [{**favorite, "name": "\ud800"}],
        [{**favorite, "fromMs": None}], [{**favorite, "untilMs": 16901}],
        [{**favorite, "fromMs": 0.001}], [{**favorite, "fromMs": 8071}],
        [favorite, {**favorite, "name": "不同名称"}], [favorite, {**favorite, "fromMs": 0}],
        [{"name": str(i), "fromMs": i, "untilMs": i+1} for i in range(9)],
    ]:
        invalid_files.append((json.dumps({**saved, "format": "eva-project/v2", "favorites": items}).encode(),))
    for patch in [
        {"format": "eva-project/v2"}, {"extra": True}, {"group": "__proto__"},
        {"key": "constructor"}, {"skin": "unknown"}, {"mode": "Static"},
        {"layout": "mini"}, {"speed": "1.5"}, {"loop": 0}, {"highContrast": "false"},
        {"scenes": ["quiet", "quiet"]}, {"playlist": ["unknown"]}, {"scenes": ["happy"]},
        {"positionMs": 4501}, {"positionMs": -1}, {"fromMs": 8071}, {"untilMs": 16901},
        {"positionMs": 0.001}, {"fromMs": -1}, {"fromMs": None, "untilMs": 0},
    ]:
        invalid_files.append((json.dumps({**saved, **patch}).encode(),))
    for invalid in invalid_files:
        upload(*invalid)
        assert page.evaluate("applyProject.disabled && el('project-preview').hidden && projectStatus.classList.contains('error')")
        assert page.evaluate(state) == before

    # An old read must never supply a candidate to a reopened dialog.
    page.evaluate("""raw => {
        const file = new File([raw], 'slow.json', {type:'application/json'});
        file.arrayBuffer = () => new Promise(resolve => {
            window.finishProject = () => resolve(new TextEncoder().encode(raw));
        });
        const transfer = new DataTransfer();
        transfer.items.add(file);
        projectFile.files = transfer.files;
        window.slowRead = projectFile.onchange();
    }""", raw.decode())
    page.click("#cancel-project")
    page.click("#projects")
    page.evaluate("finishProject(); slowRead")
    assert page.evaluate("applyProject.disabled && !projectStatus.textContent")
    upload(raw.ljust(4096), "resume.JSON", "", picker=True)
    page.click("#apply-project")
    assert page.evaluate("!playing && !preview && !project.open && document.activeElement === stage")
    assert page.evaluate("currentProject()") == saved
    assert page.evaluate("cutUndo.disabled && cutRedo.disabled")
    assert page.text_content("#art") == frame
    assert page.evaluate("programScrub.value === '8070' && el('cut').open && !cutPreview.disabled")

    # Single-ended marks survive and invalid edits can still be replaced.
    page.fill("#cut-end", "")
    page.click("#projects")
    open_end = download(page, "#save-project")
    page.click("#cancel-project")
    page.fill("#cut-end", "1")
    page.click("#projects")
    assert page.evaluate("saveProject.disabled && !el('open-project').disabled")
    upload(open_end)
    page.click("#apply-project")
    assert page.evaluate("!cutEnd.value && cutStart.value === '4.357' && !playing && cutUndo.disabled && cutRedo.disabled")
    # Restoring the same standalone clip has no timeline change to clear
    # history implicitly. Its imported marks must still be a fresh baseline.
    page.click("#all")
    page.fill("#cut-start", "0.387")
    page.click("#projects")
    same_clip = download(page, "#save-project")
    page.click("#cancel-project")
    page.fill("#cut-end", "1.902")
    page.click("#cut-undo")
    page.click("#favorite-toggle")
    page.click("#favorite-save")
    assert page.evaluate("favorites.length === 1")
    assert page.evaluate("!program && !cutRedo.disabled && !cutUndo.disabled")
    page.click("#projects")
    upload(same_clip)
    page.click("#apply-project")
    assert page.evaluate("""cutStart.value === '0.387' && !cutEnd.value && cutUndo.disabled &&
        cutRedo.disabled && !favorites.length && favoriteBody.hidden && favoriteUndo.disabled && favoriteRedo.disabled""")
    page.click("#projects")
    upload(raw)
    page.emulate_media(reduced_motion="reduce")
    page.wait_for_function("mode.disabled && !project.open && !program && !playing")
    page.click("#story")
    page.click("#tiny")
    page.click("#steps button:last-child")
    page.click("#projects")
    still = download(page, "#save-project")
    assert json.loads(still)["mode"] == "Static"
    upload(raw)
    assert page.evaluate("applyProject.disabled && !playing && projectStatus.textContent.includes('静态')")
    page.click("#cancel-project")
    page.click("#daily")
    page.click("#projects")
    upload(still)
    page.click("#apply-project")
    assert page.evaluate("mode.disabled && !playing && play.disabled && mini && group === 'stories'")
    assert page.evaluate("currentProject()") == json.loads(still)
    print("project round trip, boundaries, delayed reads and reduced motion passed", flush=True)


def verify(page):
    page.evaluate("scrub.value = 0; scrub.oninput()")
    assert download(page, "#save").decode() == page.locator("#art").text_content() + "\n"
    with Image.open(io.BytesIO(download(page, "#png"))) as image:
        assert image.format == "PNG" and not image.is_animated
        assert image.size == (1368, 1044)
        image.verify()
    page.click("#loop")
    # The original whole-clip action ignores the marked range.
    page.click("#cut summary")
    page.fill("#cut-start", "1.125")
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
    verify_playlist(page)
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
            preview = args.preview.read_text(encoding="utf-8")
            for check in [verify_favorites, verify_cut_shift, verify_storyboard, verify_projects, verify, verify_lineup,
                          verify_lineup_animation, verify_selection]:
                page = chromium.new_page(viewport={"width": 1280, "height": 800}, reduced_motion="no-preference",
                                         has_touch=check in (verify_favorites, verify_cut_shift, verify_storyboard),
                                         offline=True)
                page.set_content(preview)
                check(page)
                page.close()
        finally:
            chromium.close()
