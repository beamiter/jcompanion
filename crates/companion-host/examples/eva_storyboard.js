// The sheet uses source milliseconds. Reading the rendered atlas directly
// keeps the player's clock, selection, preview bookmark and history intact.
const cutBoard = el('cut-board');
function storyboardPlan(from, until) {
  const column = mini ? 3 : compact ? 2 : 1;
  const parts = [];
  let start = 0;
  for (const clip of program ? programClips() : [track]) {
    const end = start + clip.frames.at(-1)[0];
    if (end > from && start < until) parts.push({clip, start, end});
    start = end;
  }
  // Include both boundary images without ever sampling the exclusive end.
  // For a very short cut, each available millisecond appears exactly once.
  const count = Math.min(6, until - from);
  const samples = Array.from({length:count}, (_, i) => {
    const at = from + Math.round((until - from - 1) * i / Math.max(1, count - 1));
    const part = parts.findIndex(p => at < p.end);
    const {clip, start} = parts[part];
    const local = at - start;
    const frame = clip.frames.find(f => f[0] > local);
    const step = clip.steps?.findLast(([time]) => time <= local)?.[1];
    const scene = groups[group][clip.key];
    return {at, part, indices:grids[frame[column]], label:step ? scene + ' · ' + step : scene};
  });
  return {from, until, parts, samples};
}

function storyboardSheet({from, until, parts, samples}) {
  const sheet = document.createElement('canvas'), tile = document.createElement('canvas');
  const width = 912, gap = 42, margin = 72, heading = 256, caption = 100;
  const rows = samples.length > 3 ? 2 : 1;
  const cols = Math.ceil(samples.length/rows);
  const first = samples[0].indices;
  const cell = Math.floor(width / (gridColumns(first[0]) + 4));
  const height = (first.length + 2)*cell*2;
  sheet.width = margin*2 + cols*width + (cols-1)*gap;
  sheet.height = heading + rows*(height + caption) + (rows-1)*gap + margin;
  const ctx = sheet.getContext('2d');
  const base = high ? '#000' : '#0c121d', panel = high ? '#000' : '#182333';
  const ink = high ? '#fff' : '#f1f5fa', muted = high ? '#fff' : '#b2c2d6';
  const rule = high ? '#fff' : '#354357';
  const accents = ['#85f2cc','#a3baff','#ffcf8f','#f3a9d6'];
  const accent = i => high ? '#fff' : accents[i % accents.length];
  const seconds = ms => (ms / 1000).toFixed(3);
  const right = sheet.width - margin;
  function text(value, x, y, size, color, align = 'left', mono = false) {
    ctx.font = '600 ' + size + 'px ' + (mono ? '"DejaVu Sans Mono", monospace' :
      'system-ui, "Noto Sans CJK SC", sans-serif');
    ctx.fillStyle = color;
    ctx.textAlign = align;
    ctx.textBaseline = 'middle';
    ctx.fillText(value, x, y);
  }
  ctx.fillStyle = base;
  ctx.fillRect(0, 0, sheet.width, sheet.height);
  ctx.save();
  ctx.translate(margin-6, 46);
  ctx.scale(3.5, 3.5);
  for (const path of document.querySelectorAll('h1 path')) {
    ctx.fillStyle = path.hasAttribute('fill') ? base : accent(0);
    ctx.fill(new Path2D(path.getAttribute('d')));
  }
  ctx.restore();
  text('Eva', margin+98, 80, 66, accent(0));
  text('选段分镜', margin+252, 80, 52, ink);
  text(seconds(from) + ' – ' + seconds(until) + ' s', right, 80, cols === 1 ? 36 : 46, ink, 'right', true);
  const look = [track.skin, mode.selectedOptions[0].textContent, el('grid').textContent];
  if (high) look.push('高对比度');
  text(look.join('   ·   '), margin, 151, cols === 1 ? 28 : 34, muted);
  const duration = seconds(until - from) + ' 秒   ·   ' + samples.length + ' 帧';
  text((cols === 1 ? '' : '原速时间轴   ·   ') + duration, right, 151, cols === 1 ? 28 : 34, muted, 'right');

  // The colored spans show actual scene boundaries, even for a long
  // playlist in which not every scene receives a sample.
  const xAt = ms => margin + (right-margin)*(ms-from)/(until-from);
  parts.forEach(({start, end}, i) => {
    const x = xAt(Math.max(start, from)), stop = xAt(Math.min(end, until));
    ctx.fillStyle = accent(i);
    ctx.fillRect(x, 205, stop-x, 6);
  });
  samples.forEach(({at, part, indices, label}, i) => {
    ctx.beginPath();
    ctx.arc(xAt(at), 208, 11, 0, 2*Math.PI);
    ctx.fillStyle = accent(part);
    ctx.fill();
    ctx.strokeStyle = base;
    ctx.lineWidth = 4;
    ctx.stroke();

    const row = Math.floor(i/cols);
    const inRow = Math.min(cols, samples.length-row*cols);
    const x = margin + (i%cols + (cols-inRow)/2)*(width+gap);
    const y = heading + row*(height+caption+gap);
    const background = high ? '#000' : rgb(parts[part].clip.bg);
    ctx.fillStyle = background;
    ctx.fillRect(x, y, width, height);
    drawGrid(tile, indices, {cell, palette:palettes[Number(high)], background});
    ctx.drawImage(tile, x + Math.floor((width-tile.width)/2), y);
    ctx.fillStyle = panel;
    ctx.fillRect(x, y+height, width, caption);
    ctx.lineWidth = 2;
    ctx.strokeStyle = rule;
    ctx.strokeRect(x-1, y-1, width+2, height+caption+2);
    const mid = y+height+caption/2;
    text('0'+(i+1), x+30, mid, 36, accent(part), 'left', true);
    ctx.fillStyle = rule;
    ctx.fillRect(x+96, mid-21, 2, 42);
    text(label, x+124, mid, 36, ink);
    text(seconds(at)+' s', x+width-30, mid, 34, muted, 'right', true);
  });
  return sheet;
}

cutBoard.onclick = () => {
  if (cutBoard.disabled || cutBoard.hasAttribute('aria-disabled') || project.open || lineup.open) return;
  const {from, until} = cutBounds(), source = cutSource;
  const layout = mini ? 'mini' : compact ? 'compact' : 'wide';
  const name = ['eva', track.skin, 'storyboard', from+'-'+until+'ms', layout].join('-') + '.png';
  cutBoard.setAttribute('aria-disabled', 'true');
  updateAnimationButton();
  const message = el('cut-message');
  message.textContent = '正在生成分镜图…';
  const finish = blob => {
    cutBoard.removeAttribute('aria-disabled');
    updateAnimationButton();
    if (blob) download(blob, name);
    const current = cutBounds();
    if (source === cutSource && current.from === from && current.until === until) {
      message.textContent = blob ? '已生成选段分镜图。' : '分镜图生成失败，请重试。';
      message.classList.toggle('error', !blob);
    }
  };
  try {
    storyboardSheet(storyboardPlan(from, until)).toBlob(finish);
  } catch {
    finish(null);
  }
};
