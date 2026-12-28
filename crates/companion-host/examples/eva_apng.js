// Offline animated PNG export. Hold at most one uncompressed frame between
// writes. All playback settings are captured before the first asynchronous step.
const animation = el('animation'), programExport = el('program-export');
const compareAnimation = el('compare-animation');
const pauseExport = el('pause-export'), comparePause = el('compare-pause');
const cutExport = el('cut-export'), cutStart = el('cut-start'), cutEnd = el('cut-end');
const cutPreview = el('cut-preview'), cutScene = el('cut-scene');
const cutPause = el('cut-pause'), cutProgress = el('cut-progress');
const favoriteExport = el('favorite-export'), favoritePause = el('favorite-pause');
const favoriteDuration = el('favorite-duration');
const markStart = el('mark-start'), markEnd = el('mark-end'), cutClear = el('cut-clear');
const exportMessage = el('export-message');
let exporting = null;

function animationPlan(clips, grid, highContrast, from = 0, until = Infinity, plan = []) {
  let offset = 0;
  for (const clip of clips) {
    const background = highContrast ? '#000' : rgb(clip.bg);
    let previous = offset;
    for (const frame of clip.frames) {
      // Intersect this hold with [from, until) on the original timeline.
      // Preserve integer milliseconds until the encoder applies the rate.
      const end = offset + frame[0];
      const delay = Math.min(end, until) - Math.max(previous, from);
      previous = end;
      if (delay <= 0) continue;
      const id = frame[grid], last = plan.at(-1);
      // A beat can change the wide layout while leaving the compact one still.
      // Repeated favorites can exceed the 16-bit APNG delay numerator.
      if (last?.id === id && last.background === background && last.delay + delay <= 65535) last.delay += delay;
      else plan.push({id, delay, background});
    }
    offset = previous;
  }
  return plan;
}

function programClips() {
  return program.map(({id}) => tracks.find(t =>
    t.key === id && t.skin === track.skin && t.mode === track.mode));
}

function favoritePlan(grid) {
  const plan = [], clips = program ? programClips() : [track];
  for (const {from, until} of favoriteSequence()) animationPlan(clips, grid, high, from, until, plan);
  return plan;
}
function updateFavoriteActions(grid, busy) {
  const active = exporting?.button === favoriteExport;
  const items = outputFavorites(), empty = !items.length || play.disabled;
  const actions = el('favorite-actions');
  actions.hidden = (!favorites.length || play.disabled) && !active;
  // The shared export status already announces pauses and completion.
  // Keep this live region quiet while it displays per-frame progress.
  favoriteDuration.setAttribute('aria-busy', active);
  favoritePlay.disabled = empty;
  favoriteBoard.hidden = active;
  favoriteBoard.disabled = empty || !!exporting || comparePNG.hasAttribute('aria-disabled') ||
    cutBoard.hasAttribute('aria-disabled') || el('png').hasAttribute('aria-disabled');
  if (actions.hidden) {
    favoriteExport.disabled = true;
    return;
  }
  const subject = favoritePicks ? '所选' : '收藏';
  favoritePlay.textContent = (preview?.sequence ? '重播' : '连播') + subject;
  favoritePlay.title = '按列表顺序预览' + (favoritePicks ? '所选' : '全部') + '收藏，保留当前选段';
  favoriteBoard.textContent = subject + '分镜 PNG';
  favoritePlay.hidden = active;
  favoritePause.hidden = !active;
  favoritePause.textContent = exporting?.paused ? '继续导出' : '暂停导出';
  favoriteExport.textContent = active ? '取消导出' : '导出' + subject + '动图';
  const plan = exporting ? [] : favoritePlan(grid);
  const still = !plan.some(f => f.id !== plan[0].id || f.background !== plan[0].background);
  favoriteExport.disabled = exporting ? !active : empty || busy || !window.CompressionStream || still;
  favoriteExport.title = active ? '停止本次导出' : empty ? '请先挑选收藏' : exporting ? '请等待当前动图导出结束' :
    !window.CompressionStream ? '此浏览器不支持动图导出' :
    still ? '收藏画面没有变化' : '按列表顺序导出' + (favoritePicks ? '所选' : '全部') + '收藏，使用当前速度和循环设置';
  if (!active) {
    const total = items.reduce((sum, item) => sum + item.untilMs - item.fromMs, 0);
    const count = favoritePicks ? '已选 ' + items.length + ' / ' + favorites.length + ' · ' : '';
    const summary = count + (empty ? '请先勾选' : '原速 ' + seconds(total) + ' 秒 · ' +
      (still && !exporting ? '画面无变化' : rate + '×'));
    if (favoriteDuration.textContent !== summary) favoriteDuration.textContent = summary;
  }
}

// A selection belongs to one timeline, not the currently visible frame.
// Keep marks across seeks and program transitions, including loop wrap.
let cutSource, cutLength;
const cutUndo = el('cut-undo'), cutRedo = el('cut-redo');
const cutHistory = [], cutHistoryLimit = 50;
let cutIndex = 0;
function resetCutHistory() {
  cutHistory.length = 0;
  cutHistory.push([cutStart.value, cutEnd.value]);
  cutIndex = 0;
}
function unfinishedCut() {
  // A partial number such as "-" has an empty value. Never save it as
  // a deliberate blank endpoint. Undo can still discard that input.
  return cutStart.validity.badInput || cutEnd.validity.badInput;
}
function changedCut() {
  const [from, until] = cutHistory[cutIndex];
  return cutStart.value !== from || cutEnd.value !== until;
}
function commitCut() {
  if (unfinishedCut() || !changedCut()) return;
  cutHistory.length = cutIndex + 1;
  cutHistory.push([cutStart.value, cutEnd.value]);
  if (cutHistory.length > cutHistoryLimit + 1) cutHistory.shift();
  cutIndex = cutHistory.length - 1;
}
function editCut(from, until) {
  leavePreviewAtPlayhead();
  // Finish any field edit first. Replacing both endpoints is one step.
  commitCut();
  cutStart.value = from;
  cutEnd.value = until;
  commitCut();
  updateAnimationButton();
}
function restoreCut(delta) {
  leavePreviewAtPlayhead();
  if (!unfinishedCut()) {
    commitCut();
    if (cutHistory[cutIndex + delta]) cutIndex += delta;
  }
  [cutStart.value, cutEnd.value] = cutHistory[cutIndex];
  updateAnimationButton();
}
cutUndo.onclick = () => restoreCut(-1);
cutRedo.onclick = () => restoreCut(1);
// Only the focused artwork owns these shortcuts. Number fields retain
// the browser's own undo stack until the edit is committed.
stage.addEventListener('keydown', e => {
  if (e.defaultPrevented || e.isComposing || e.altKey || e.ctrlKey === e.metaKey ||
      viewing() || project.open || editor.open || lineup.open) return;
  const key = e.key.toLowerCase();
  const button = key === 'z' ? (e.shiftKey ? cutRedo : cutUndo) :
    key === 'y' && e.ctrlKey && !e.shiftKey ? cutRedo : null;
  if (!button || button.disabled) return;
  e.preventDefault();
  if (!e.repeat) {
    el('cut').open = true;
    button.click();
  }
});
function cutBounds() {
  const from = cutStart.value ? Math.round(cutStart.valueAsNumber*1000) : 0;
  const until = cutEnd.value ? Math.round(cutEnd.valueAsNumber*1000) : cutLength;
  return {from, until};
}
const cutBand = el('cut-band'), cutStep = el('cut-step');
const cutLeft = el('cut-left'), cutRight = el('cut-right');
const seconds = ms => (ms/1000).toFixed(3);
let cutDrag = null;
function showCutPosition(from, until) {
  const span = until - from, limit = cutLength - span;
  const range = seconds(from) + ' – ' + seconds(until) + ' 秒';
  el('cut-scope').textContent = (program ? '全程' : '本段') + ' · ' + range;
  const thumb = cutBand.lastElementChild;
  thumb.style.width = (100*span/cutLength)+'%';
  thumb.style.setProperty('--position', limit ? from/limit : 0);
  cutBand.setAttribute('aria-valuemax', limit);
  cutBand.setAttribute('aria-valuenow', from);
  cutBand.setAttribute('aria-valuetext', range + '，时长 ' + seconds(span) + ' 秒');
}
function updateCutShift(from, until) {
  const unavailable = cutPreview.disabled;
  el('cut-shift').hidden = unavailable;
  cutLeft.disabled = unavailable || from === 0;
  cutRight.disabled = unavailable || until === cutLength;
  cutStep.disabled = cutLeft.disabled && cutRight.disabled;
  cutBand.setAttribute('aria-disabled', cutStep.disabled);
  cutBand.tabIndex = cutStep.disabled ? -1 : 0;
  if (cutDrag && (unavailable || from !== cutDrag.from || until !== cutDrag.until)) cutDrag = null;
  if (unavailable) el('cut-scope').textContent = (program ? '全程' : '本段') + ' · ' + seconds(cutLength) + ' 秒';
  else if (!cutDrag) showCutPosition(from, until);
}
function shiftCut(delta) {
  if (cutStep.disabled || !delta) return;
  const {from, until} = cutBounds();
  const move = Math.max(-from, Math.min(delta, cutLength - until));
  if (move) editCut(seconds(from + move), seconds(until + move));
}
cutStep.onchange = () => {
  const step = cutStep.selectedOptions[0].textContent;
  cutLeft.setAttribute('aria-label', cutLeft.title = '选段左移 ' + step);
  cutRight.setAttribute('aria-label', cutRight.title = '选段右移 ' + step);
};
cutStep.onchange();
cutLeft.onclick = () => shiftCut(-cutStep.value);
cutRight.onclick = () => shiftCut(+cutStep.value);
cutBand.onkeydown = e => {
  if (e.altKey || e.metaKey || e.ctrlKey || e.shiftKey || e.isComposing || cutStep.disabled) return;
  const step = +cutStep.value;
  const delta = {ArrowLeft:-step, ArrowDown:-step, ArrowRight:step, ArrowUp:step,
    Home:-cutLength, End:cutLength, PageDown:-1000, PageUp:1000}[e.key];
  if (typeof delta !== 'number' && !(cutDrag && e.key === 'Escape')) return;
  e.preventDefault();
  if (!cutDrag) shiftCut(delta);
  else if (e.key === 'Escape') cancelCutDrag();
};
// While dragging, update only the band and timestamp. Commit both marks
// on release so history, preview and thumbnails see one atomic edit.
function dragOffset(e) {
  const {x, start, scale, from, until} = cutDrag;
  return Math.max(-from, Math.min(Math.round(start + (e.clientX - x)*scale), cutLength - until));
}
cutBand.onpointerdown = e => {
  if (!e.isPrimary || e.button !== 0 || cutStep.disabled || cutDrag) return;
  cutBand.focus({preventScroll:true});
  cutBand.setPointerCapture(e.pointerId);
  const {from, until} = cutBounds();
  const rail = cutBand.getBoundingClientRect(), thumb = cutBand.lastElementChild.getBoundingClientRect();
  // Grab anywhere on the band without snapping its center to the pointer.
  const scale = (cutLength - until + from) / (rail.width - thumb.width || 1);
  const start = e.clientX >= thumb.left && e.clientX <= thumb.right ? 0 :
    (e.clientX - rail.left - thumb.width/2)*scale - from;
  cutDrag = {id:e.pointerId, x:e.clientX, start, scale, from, until};
  cutBand.onpointermove(e);
};
cutBand.onpointermove = e => {
  if (cutDrag?.id !== e.pointerId) return;
  const delta = dragOffset(e);
  showCutPosition(cutDrag.from + delta, cutDrag.until + delta);
};
cutBand.onpointerup = e => {
  if (cutDrag?.id !== e.pointerId) return;
  const delta = dragOffset(e);
  cancelCutDrag();
  shiftCut(delta);
};
function cancelCutDrag() {
  if (!cutDrag) return;
  showCutPosition(cutDrag.from, cutDrag.until);
  cutDrag = null;
}
cutBand.onblur = cancelCutDrag;
cutBand.onpointercancel = cutBand.onlostpointercapture = e => {
  if (cutDrag?.id === e.pointerId) cancelCutDrag();
};
function updateCut(grid) {
  const source = program || group + '/' + key;
  const length = program ? program.at(-1).end : track.frames.at(-1)[0];
  if (source !== cutSource || length !== cutLength || play.disabled) {
    preview = null;
    cutSource = source;
    cutLength = length;
    cutStart.value = cutEnd.value = '';
    resetCutHistory();
    resetFavorites();
    cutStart.max = cutEnd.max = cutEnd.placeholder = seconds(length);
    const thumb = cutBand.lastElementChild;
    cutBand.replaceChildren(thumb);
    for (const {start} of program?.slice(1) || []) {
      const tick = document.createElement('b');
      tick.style.left = (100*start/length)+'%';
      cutBand.insertBefore(tick, thumb);
    }
  }
  cutStart.disabled = cutEnd.disabled = markStart.disabled = markEnd.disabled = play.disabled;
  const pending = unfinishedCut() || changedCut();
  cutUndo.disabled = play.disabled || (!pending && cutIndex === 0);
  cutRedo.disabled = play.disabled || pending || cutIndex === cutHistory.length - 1;
  const invalid = !cutStart.validity.valid || !cutEnd.validity.valid;
  const empty = !invalid && !cutStart.value && !cutEnd.value;
  cutClear.disabled = empty;
  const {from, until} = cutBounds();
  const selected = !invalid && !empty && until > from;
  cutPreview.disabled = play.disabled || !selected;
  updateFavorites();
  updateStoryboard();
  cutBoard.disabled = cutPreview.disabled || !!exporting || comparePNG.hasAttribute('aria-disabled') ||
    favoriteBoard.hasAttribute('aria-disabled') || el('png').hasAttribute('aria-disabled');
  cutPreview.textContent = preview && !preview.sequence ? '重新预览' : '预览选段';
  updateCutShift(from, until);
  let warning = '', plan;
  if (play.disabled) warning = '静态画面无法播放或导出动图。';
  else if (invalid) warning = '请输入 0 至 ' + seconds(length) + ' 秒，最多三位小数。';
  else if (until <= from) warning = '终点必须晚于起点。';
  else if (!window.CompressionStream) warning = '此浏览器不支持动图导出。' + (selected ? '可保存分镜图。' : '');
  else if (selected) {
    plan = animationPlan(program ? programClips() : [track], grid, high, from, until);
    if (plan.length < 2) warning = '选段画面没有变化，可保存分镜图。';
  }
  const message = el('cut-message');
  message.classList.toggle('error', !!warning && !empty);
  const hint = warning || (empty ? '标记当前位置或输入秒数。未填的一端默认片头或片尾。' :
    rate + '× · 导出时长 ' + seconds((until-from)/rate) + ' 秒');
  if (message.textContent !== hint) message.textContent = hint;
  return selected && !warning ? {from, until, plan} : null;
}
for (const [button, input] of [[markStart, cutStart], [markEnd, cutEnd]]) {
  button.onclick = () => {
    if (playing) play.click();
    const at = preview?.ended ? preview.until : sceneOffset() + elapsed;
    const value = (Math.round(at)/1000).toFixed(3);
    if (input === cutStart) editCut(value, cutEnd.value);
    else editCut(cutStart.value, value);
  };
  input.oninput = () => {
    leavePreviewAtPlayhead();
    updateAnimationButton();
  };
  input.onchange = input.onblur = commitCut;
  input.onkeydown = e => {
    if (e.key === 'Enter' && !e.isComposing) commitCut();
  };
}
cutClear.onclick = () => {
  editCut('', '');
  cutStart.focus();
};
cutScene.onclick = () => {
  if (!program || play.disabled) return;
  if (playing) play.click();
  const scene = program.find(item => item.id === key);
  editCut((scene.start/1000).toFixed(3), (scene.end/1000).toFixed(3));
};

// Merge timestamps, not frame numbers. Each shorter gesture holds its
// final pose until the last skin finishes. The plan references existing
// row arrays, so its size is independent of the exported pixel count.
function lineupPlan(clips, grid) {
  const ends = new Set(clips.flatMap(clip => clip.frames.map(frame => frame[0])));
  const steps = clips[0].steps;
  for (const [at] of steps || []) if (at) ends.add(at);
  const plan = [];
  let at = 0;
  for (const end of [...ends].sort((a,b) => a-b)) {
    const portraits = clips.map(({frames}) => {
      const frame = frames.find(f => f[0] > at) || frames.at(-1);
      return grids[frame[grid]];
    });
    const step = steps?.findLast(([time]) => time <= at)?.[1];
    const last = plan.at(-1);
    if (last && last.step === step && last.portraits.every((rows, i) => rows === portraits[i])) {
      last.delay += end-at;
    } else {
      plan.push({portraits, step, delay:end-at});
    }
    at = end;
  }
  return plan;
}

function pngChunk(tag, ...parts) {
  const size = parts.reduce((sum, bytes) => sum + bytes.length, 0);
  const chunk = new Uint8Array(size + 12);
  const view = new DataView(chunk.buffer);
  view.setUint32(0, size);
  chunk.set(new TextEncoder().encode(tag), 4);
  let offset = 8;
  for (const bytes of parts) {
    chunk.set(bytes, offset);
    offset += bytes.length;
  }
  let crc = 0xffffffff;
  for (let i = 4; i < offset; i++) crc = (crc >>> 8) ^ crcTable[(crc ^ chunk[i]) & 255];
  view.setUint32(offset, ~crc);
  return chunk;
}

const crcTable = Uint32Array.from({length: 256}, (_, value) => {
  for (let i = 0; i < 8; i++) value = (value >>> 1) ^ ((value & 1) ? 0xedb88320 : 0);
  return value;
});

function uint32(...values) {
  const data = new Uint8Array(values.length * 4);
  const view = new DataView(data.buffer);
  values.forEach((v, i) => view.setUint32(i * 4, v));
  return data;
}

// Compare packed RGBA pixels, retaining the last opaque picture in previous.
// Transparent pixels keep their old color under APNG's OVER operation.
// Erased glyphs still write their opaque background color.
function pixelDelta(current, previous, top, stride) {
  let left = stride, right = -1, first = current.length, last = -1;
  for (let i = 0, j = top * stride; i < current.length; i++, j++) {
    if (current[i] === previous[j]) {
      current[i] = 0;
      continue;
    }
    previous[j] = current[i];
    const x = i % stride;
    left = Math.min(left, x);
    right = Math.max(right, x);
    first = Math.min(first, i);
    last = i;
  }
  // Different color IDs can be identical in high contrast. Preserve the delay.
  if (last < 0) return [0, 0, 1, 1];
  const y = Math.floor(first / stride);
  return [left, y, right - left + 1, Math.floor(last / stride) - y + 1];
}

async function compressPixels(pixels, stride, x, y, width, height) {
  // Each RGBA scanline starts with a zero filter byte.
  const rowBytes = width * 4;
  const scanlines = new Uint8Array((rowBytes + 1) * height);
  for (let row = 0; row < height; row++) {
    const offset = ((row + y) * stride + x) * 4;
    scanlines.set(pixels.subarray(offset, offset + rowBytes), row * (rowBytes + 1) + 1);
  }
  const encoded = new ReadableStream({
    start(controller) {
      controller.enqueue(scanlines);
      controller.close();
    }
  }).pipeThrough(new CompressionStream('deflate'));
  return new Uint8Array(await new Response(encoded).arrayBuffer());
}

function clipPainter(canvas, style) {
  return (frame, previous) => {
    // A new background must also replace every pixel in the margins.
    const current = grids[frame.id];
    const prior = previous?.background === frame.background ? grids[previous.id] : null;
    drawGrid(canvas, current, {...style, background: frame.background}, prior);
    if (!prior) return [0, canvas.height];
    const changed = (row, j) => row !== prior[j];
    const first = current.findIndex(changed), last = current.findLastIndex(changed);
    const line = style.cell * 2;
    return [(first+1)*line, (last-first+1)*line];
  };
}

async function animatedPng(plan, lineupClips, speed, repeat, job) {
  const signal = job.controller.signal;
  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d', {willReadFrequently: true});
  const paint = lineupClips ? lineupPainter(canvas, lineupClips, plan[0].portraits[0], true)
                            : clipPainter(canvas, exportStyle());
  const chunks = [Uint8Array.of(137,80,78,71,13,10,26,10)];
  let sequence = 0, previous;
  let nextYield = performance.now() + 50;
  for (const [i, frame] of plan.entries()) {
    // In-memory streams can finish entirely in microtasks. Let progress paint
    // and dispatch cancellation even when compression never yields to input.
    if (performance.now() >= nextYield) {
      await new Promise(resolve => setTimeout(resolve, 0));
      nextYield = performance.now() + 50;
    }
    if (job.paused) await job.paused;
    signal.throwIfAborted();
    job.progress = (i+1) + ' / ' + plan.length;
    showExportStatus('正在导出 ' + job.progress, true);
    // Only read back the region containing changed rows or portraits.
    const [top, band] = paint(frame, plan[i-1]);
    if (!i) {
      chunks.push(pngChunk('IHDR', uint32(canvas.width, canvas.height), Uint8Array.of(8,6,0,0,0)));
      chunks.push(pngChunk('acTL', uint32(plan.length, repeat ? 0 : 1)));
    }
    // Delay in seconds as an exact rational, including 1.5×. The longest
    // resident hold is 32,000 ms, within the unsigned 16-bit numerator.
    const timing = new Uint8Array(6);
    const view = new DataView(timing.buffer);
    view.setUint16(0, frame.delay);
    view.setUint16(2, speed * 1000);
    if (i) timing[5] = 1; // APNG_BLEND_OP_OVER
    const pixels = ctx.getImageData(0, top, canvas.width, band).data;
    const packed = new Uint32Array(pixels.buffer);
    const [x, y, width, height] = previous ? pixelDelta(packed, previous, top, canvas.width)
                                         : [0, 0, canvas.width, canvas.height];
    if (!previous) previous = packed;
    chunks.push(pngChunk('fcTL', uint32(sequence++, width, height, x, top + y), timing));
    const data = await compressPixels(pixels, canvas.width, x, y, width, height);
    if (job.paused) await job.paused;
    signal.throwIfAborted();
    chunks.push(i ? pngChunk('fdAT', uint32(sequence++), data) : pngChunk('IDAT', data));
  }
  return new Blob([...chunks, pngChunk('IEND')], {type:'image/png'});
}

function showExportStatus(text, busy = false) {
  if (exporting?.button === cutExport) cutProgress.textContent = text;
  if (exporting?.button === favoriteExport) favoriteDuration.textContent = text;
  // Announce a pause or result once instead of reading every frame.
  for (const message of [exportMessage, compareStatus]) {
    message.setAttribute('aria-busy', busy);
    message.textContent = text;
  }
}

function updateAnimationButton() {
  const grid = mini ? 3 : compact ? 2 : 1;
  const selection = updateCut(grid);
  const busy = comparePNG.hasAttribute('aria-disabled') || cutBoard.hasAttribute('aria-disabled') ||
    favoriteBoard.hasAttribute('aria-disabled');
  updateFavoriteActions(grid, busy);
  const still = clip => clip.frames.every(frame => frame[grid] === clip.frames[0][grid]);
  const stillClip = play.disabled || still(track);
  const stillLineup = play.disabled || !lineup.open || tiles.every(t => still(t.clip));
  projects.disabled = busy || !!exporting || el('png').hasAttribute('aria-disabled');
  projects.title = projects.disabled ? '请等待导出完成或取消导出' : '保存或恢复本地编辑进度';
  favoriteProject.hidden = !favoritePicks || exporting?.button === favoriteExport;
  favoriteProject.disabled = favoriteProject.hidden || projects.disabled || favoritePlay.disabled;
  const cutting = exporting?.button === cutExport;
  cutScene.hidden = !program || cutting;
  cutPause.hidden = cutProgress.hidden = !cutting;
  cutPreview.hidden = cutClear.hidden = el('cut-message').hidden = cutting;
  cutPause.textContent = exporting?.paused ? '继续选段导出' : '暂停选段导出';
  cutExport.disabled = exporting ? !cutting : busy || !selection;
  cutExport.textContent = cutting ? '取消选段导出' : '导出选段动图';
  cutExport.title = cutting ? '停止本次导出' : '只导出当前皮肤的选段，不影响其他导出';
  // There is one encoder. Its controls stay reachable when entering or
  // leaving comparison, changing tabs, or ending continuous playback.
  programExport.hidden = !program && exporting?.button !== programExport;
  comparePNG.hidden = !!exporting;
  for (const pause of [pauseExport, comparePause]) {
    pause.hidden = !exporting;
    pause.textContent = exporting?.paused ? '继续导出' : '暂停导出';
  }
  for (const button of [animation, programExport, compareAnimation]) {
    const whole = button === programExport, compare = button === compareAnimation;
    const active = exporting && (compare || exporting.button === button ||
      ((exporting.button === compareAnimation || exporting.button === favoriteExport || cutting) && button === animation));
    const disabled = whole ? !program : compare ? stillLineup : stillClip;
    button.disabled = exporting ? !active : busy || !window.CompressionStream || disabled;
    button.textContent = active ? '取消导出' : compare ? '导出对照动图' :
      whole ? '导出整场动图' : program ? '导出本段动图' : '导出动图';
    button.title = active ? '停止本次导出' : !window.CompressionStream ? '此浏览器不支持动图导出' :
      whole ? '按连播顺序导出整场，使用当前速度和循环设置' :
      disabled ? '当前布局为静态，请尝试其他动作或尺寸' :
      compare ? '从头导出本段八套皮肤，宽 1920 像素，使用当前速度和循环设置' :
      '按当前速度和循环设置导出整段 APNG';
  }
}

pauseExport.onclick = comparePause.onclick = cutPause.onclick = favoritePause.onclick = () => {
  const job = exporting;
  if (!job || job.controller.signal.aborted) return;
  if (job.paused) {
    job.resume();
    job.paused = job.resume = null;
    showExportStatus('正在导出 ' + job.progress, true);
  } else {
    job.paused = new Promise(resolve => { job.resume = resolve; });
    showExportStatus('已暂停导出 ' + job.progress);
  }
  updateAnimationButton();
};

animation.onclick = programExport.onclick = compareAnimation.onclick = cutExport.onclick = favoriteExport.onclick = async ({currentTarget: button}) => {
  if (project.open) return;
  if (exporting) {
    exporting.controller.abort();
    return;
  }
  const whole = button === programExport, compare = button === compareAnimation;
  const collection = button === favoriteExport;
  if (collection && !outputFavorites().length) return;
  if (compare && !lineup.open) return;
  const grid = mini ? 3 : compact ? 2 : 1;
  const selection = button === cutExport ? updateCut(grid) : null;
  if (button === cutExport && !selection) return;
  const clips = compare ? tiles.map(t => t.clip) : whole ? programClips() : [track];
  const plan = collection ? favoritePlan(grid) :
    selection?.plan ?? (compare ? lineupPlan(clips, grid) : animationPlan(clips, grid, high));
  const repeat = loop.getAttribute('aria-pressed') === 'true';
  let scene = whole || (selection && program) ? 'program-' + program[0].id : key;
  if (collection) scene = 'favorites-' + outputFavorites().length;
  if (selection) scene += '-' + selection.from + '-' + selection.until + 'ms';
  const name = ['eva',compare?'8-skins':track.skin,scene,mini?'mini':compact?'compact':'wide',rate+'x','animated'].join('-')+'.png';
  const job = {button, controller:new AbortController()};
  job.controller.signal.addEventListener('abort', () => job.resume?.(), {once:true});
  exporting = job;
  updateAnimationButton();
  try {
    const blob = await animatedPng(plan, compare ? clips : null, rate, repeat, job);
    job.controller.signal.throwIfAborted();
    download(blob, name);
    showExportStatus('已生成 APNG 动图');
  } catch (error) {
    showExportStatus(error.name === 'AbortError' ? '已取消导出' : '导出失败，请尝试紧凑布局或保存单帧');
  } finally {
    exporting = null;
    updateAnimationButton();
    if (button === cutExport) {
      const message = el('cut-message');
      message.textContent = exportMessage.textContent + ' · ' + message.textContent;
    }
  }
};
