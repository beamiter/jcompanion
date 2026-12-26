// Offline animated PNG export. Hold at most one uncompressed frame between
// writes. All playback settings are captured before the first asynchronous step.
const animation = el('animation'), programExport = el('program-export');
const exportMessage = el('export-message');
let exporting = null;

function animationPlan(clips, grid, highContrast) {
  const plan = [];
  for (const clip of clips) {
    const background = highContrast ? '#000' : rgb(clip.bg);
    let previous = 0;
    for (const frame of clip.frames) {
      const id = frame[grid], delay = frame[0] - previous, last = plan.at(-1);
      // A beat can change the wide layout while leaving the compact one still.
      if (last?.id === id && last.background === background) last.delay += delay;
      else plan.push({id, delay, background});
      previous = frame[0];
    }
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

async function animatedPng(plan, style, speed, repeat, signal) {
  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d', {willReadFrequently: true});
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
    signal.throwIfAborted();
    exportMessage.textContent = '正在导出 ' + (i+1) + ' / ' + plan.length;
    // Repaint only changed rows on the retained canvas. A scene with a
    // different background must also replace every pixel in the margins.
    const current = grids[frame.id];
    const prior = i && plan[i-1].background === frame.background ? grids[plan[i-1].id] : null;
    drawGrid(canvas, current, {...style, background: frame.background}, prior);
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
    // Limit canvas readback to rows with text or color changes, then crop to
    // the exact pixel bounds. The first frame always fills the canvas.
    let top = 0, band = canvas.height;
    if (prior) {
      const changed = (row, j) => row !== prior[j];
      const first = current.findIndex(changed), last = current.findLastIndex(changed);
      const line = style.cell * 2;
      top = (first+1) * line;
      band = (last-first+1) * line;
    }
    if (i) timing[5] = 1; // APNG_BLEND_OP_OVER
    const pixels = ctx.getImageData(0, top, canvas.width, band).data;
    const packed = new Uint32Array(pixels.buffer);
    const [x, y, width, height] = previous ? pixelDelta(packed, previous, top, canvas.width)
                                         : [0, 0, canvas.width, canvas.height];
    if (!previous) previous = packed;
    chunks.push(pngChunk('fcTL', uint32(sequence++, width, height, x, top + y), timing));
    const data = await compressPixels(pixels, canvas.width, x, y, width, height);
    signal.throwIfAborted();
    chunks.push(i ? pngChunk('fdAT', uint32(sequence++), data) : pngChunk('IDAT', data));
  }
  return new Blob([...chunks, pngChunk('IEND')], {type:'image/png'});
}

function updateAnimationButton() {
  const grid = mini ? 3 : compact ? 2 : 1;
  const still = play.disabled || track.frames.every(frame => frame[grid] === track.frames[0][grid]);
  // Keep the cancel button reachable after leaving the program or switching tabs.
  programExport.hidden = !program && exporting?.button !== programExport;
  for (const button of [animation, programExport]) {
    const whole = button === programExport, active = exporting?.button === button;
    button.disabled = exporting ? !active : !window.CompressionStream || (whole ? !program : still);
    button.textContent = active ? '取消导出' : whole ? '导出整场动图' : program ? '导出本段动图' : '导出动图';
    button.title = active ? '停止本次导出' : !window.CompressionStream ? '此浏览器不支持动图导出' :
      whole ? '从连播起点导出全部表情，使用当前速度和循环设置' :
      still ? '当前布局为静态，请尝试其他动作或尺寸' : '按当前速度和循环设置导出整段 APNG';
  }
}

animation.onclick = programExport.onclick = async ({currentTarget: button}) => {
  if (exporting) {
    exporting.controller.abort();
    return;
  }
  const whole = button === programExport;
  const clips = whole ? program.map(({id}) => tracks.find(t =>
    t.key === id && t.skin === track.skin && t.mode === track.mode)) : [track];
  const plan = animationPlan(clips, mini ? 3 : compact ? 2 : 1, high);
  const repeat = loop.getAttribute('aria-pressed') === 'true';
  const scene = whole ? 'program-' + clips[0].key : key;
  const name = ['eva',track.skin,scene,mini?'mini':compact?'compact':'wide',rate+'x','animated'].join('-')+'.png';
  exporting = {button, controller: new AbortController()};
  // Announce the result once instead of reading every frame to screen readers.
  exportMessage.setAttribute('aria-busy', 'true');
  updateAnimationButton();
  try {
    const blob = await animatedPng(plan, exportStyle(), rate, repeat, exporting.controller.signal);
    download(blob, name);
    exportMessage.textContent = '已生成 APNG 动图';
  } catch (error) {
    exportMessage.textContent = error.name === 'AbortError' ? '已取消导出' : '导出失败，请尝试紧凑布局或保存单帧';
  } finally {
    exportMessage.setAttribute('aria-busy', 'false');
    exporting = null;
    updateAnimationButton();
  }
};
