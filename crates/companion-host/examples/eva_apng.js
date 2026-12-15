// Offline animated PNG export. Hold at most one uncompressed frame between
// writes. All playback settings are captured before the first asynchronous step.
const animation = el('animation');
const exportMessage = el('export-message');
let exporting = null;

function animationPlan(frames, grid) {
  const plan = [];
  let previous = 0;
  for (const frame of frames) {
    const id = frame[grid], delay = frame[0] - previous;
    // A beat can change the wide layout while leaving the compact one still.
    if (plan.at(-1)?.id === id) plan.at(-1).delay += delay;
    else plan.push({id, delay});
    previous = frame[0];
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

async function compressPixels(ctx, top, width, height) {
  const pixels = ctx.getImageData(0, top, width, height).data;
  const stride = width * 4;
  // Each RGBA scanline starts with a zero filter byte.
  const scanlines = new Uint8Array((stride + 1) * height);
  for (let y = 0; y < height; y++) {
    scanlines.set(pixels.subarray(y*stride, (y+1)*stride), y*(stride+1)+1);
  }
  const encoded = new Blob([scanlines]).stream().pipeThrough(new CompressionStream('deflate'));
  return new Uint8Array(await new Response(encoded).arrayBuffer());
}

async function animatedPng(plan, style, speed, repeat, signal) {
  const canvas = document.createElement('canvas');
  const ctx = canvas.getContext('2d', {willReadFrequently: true});
  const chunks = [Uint8Array.of(137,80,78,71,13,10,26,10)];
  let sequence = 0;
  for (const [i, frame] of plan.entries()) {
    signal.throwIfAborted();
    exportMessage.textContent = '正在导出 ' + (i+1) + ' / ' + plan.length;
    drawGrid(canvas, grids[frame.id], style);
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
    // Replace only the changed band, including any cells that became blank.
    // Row IDs incorporate both text and color. The first frame fills the canvas.
    let top = 0, height = canvas.height;
    if (i) {
      const current = grids[frame.id], prior = grids[plan[i-1].id];
      const changed = (row, j) => row !== prior[j];
      const first = current.findIndex(changed), last = current.findLastIndex(changed);
      const line = style.cell * 2;
      top = (first+1) * line;
      height = (last-first+1) * line;
    }
    chunks.push(pngChunk('fcTL', uint32(sequence++, canvas.width, height, 0, top), timing));
    const data = await compressPixels(ctx, top, canvas.width, height);
    signal.throwIfAborted();
    chunks.push(i ? pngChunk('fdAT', uint32(sequence++), data) : pngChunk('IDAT', data));
  }
  return new Blob([...chunks, pngChunk('IEND')], {type:'image/png'});
}

function updateAnimationButton() {
  const grid = mini ? 3 : compact ? 2 : 1;
  const still = play.disabled || track.frames.every(frame => frame[grid] === track.frames[0][grid]);
  animation.disabled = !exporting && (still || !window.CompressionStream);
  animation.textContent = exporting ? '取消导出' : '导出动图';
  animation.title = exporting ? '停止本次导出' : !window.CompressionStream ?
    '此浏览器不支持动图导出' : still ? '当前布局为静态，请尝试其他动作或尺寸' : '按当前速度和循环设置导出整段 APNG';
}

animation.onclick = async () => {
  if (exporting) {
    exporting.abort();
    return;
  }
  const plan = animationPlan(track.frames, mini ? 3 : compact ? 2 : 1);
  const repeat = loop.getAttribute('aria-pressed') === 'true';
  const name = ['eva',track.skin,key,mini?'mini':compact?'compact':'wide',rate+'x','animated'].join('-')+'.png';
  exporting = new AbortController();
  // Announce the result once instead of reading every frame to screen readers.
  exportMessage.setAttribute('aria-busy', 'true');
  updateAnimationButton();
  try {
    const blob = await animatedPng(plan, exportStyle(), rate, repeat, exporting.signal);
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
