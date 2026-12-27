// The sheet uses source milliseconds. Reading the rendered atlas directly
// keeps the player's clock, selection, preview bookmark and history intact.
const cutBoard = el('cut-board'), favoriteBoard = el('favorite-board');
const sceneColors = ['#85f2cc','#a3baff','#ffcf8f','#f3a9d6'];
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
    return {at, part, indices:grids[frame[column]], step, label:step ? scene + ' · ' + step : scene};
  });
  return {from, until, parts, samples};
}

function stageThumbnail(indices, bg) {
  const canvas = document.createElement('canvas');
  canvas.setAttribute('aria-hidden', 'true');
  drawGrid(canvas, indices, {
    cell:Math.floor(456/(gridColumns(indices[0])+4)), thumbnail:true,
    palette:palettes[Number(high)], background:high ? '#000' : rgb(bg)
  });
  return canvas;
}

// The time on a card always refers to the source, even in a preview.
const cutNav = el('cut-nav'), navToggle = el('cut-nav-toggle'), cutFrames = el('cut-frames');
let navSource, navView, currentSample;
function markStoryboardTime(absolute) {
  if ((!currentSample && playing) || cutNav.hidden || cutFrames.hidden) return;
  const active = playing ? null : cutFrames.querySelector('[value="' + absolute + '"]');
  if (currentSample === active) return;
  currentSample?.removeAttribute('aria-current');
  active?.setAttribute('aria-current', 'time');
  currentSample = active;
}
function updateStoryboard() {
  cutNav.hidden = cutPreview.disabled;
  if (cutNav.hidden) {
    if (navSource) cutFrames.replaceChildren();
    navSource = currentSample = null;
    return;
  }
  if (!el('cut').open || cutFrames.hidden || viewing()) return;
  const {from, until} = cutBounds();
  const variant = [from, until, track.skin, track.mode, compact, mini, high].join('/');
  // A program keeps one timeline through every scene. No frame painting
  // is needed for playback, speed changes, seeks or an export progress update.
  if (navSource !== cutSource || navView !== variant) {
    const {parts, samples} = storyboardPlan(from, until);
    while (cutFrames.childElementCount > samples.length) cutFrames.lastElementChild.remove();
    for (const [i, {at, part, indices, label, step}] of samples.entries()) {
      // Reuse the focus target when a resize switches grid or palette.
      const button = cutFrames.children[i] || document.createElement('button');
      const canvas = stageThumbnail(indices, parts[part].clip.bg);
      const caption = document.createElement('span'), time = document.createElement('small');
      caption.textContent = step || label;
      time.textContent = (at/1000).toFixed(3) + 's';
      button.value = at;
      button.style.setProperty('--scene', high ? '#fff' : sceneColors[part % sceneColors.length]);
      button.title = label + '，' + (program ? '全程 ' : '本段 ') + (at/1000).toFixed(3) + ' 秒，定位并暂停';
      button.setAttribute('aria-label', button.title);
      button.replaceChildren(canvas, caption, time);
      if (!button.parentNode) cutFrames.append(button);
    }
    navSource = cutSource;
    navView = variant;
  }
  markStoryboardTime(sceneOffset() + elapsed);
}
el('cut').ontoggle = updateStoryboard;
navToggle.onclick = () => {
  cutFrames.hidden = !cutFrames.hidden;
  navToggle.setAttribute('aria-expanded', !cutFrames.hidden);
  updateStoryboard();
};
cutFrames.onclick = e => {
  const button = e.target.closest('button');
  if (!button || cutPreview.disabled || cutFrames.hidden || viewing()) return;
  const at = Number(button.value);
  if (preview?.sequence && (at < preview.from || at >= preview.until)) leavePreviewAtPlayhead();
  if (preview) seekPreview(at, false);
  else if (program) seekProgram(at, false);
  else {
    scrub.value = at;
    scrub.oninput();
  }
  // The controls can be a full screen below the picture on a phone.
  // Return to the paused frame for immediate stepping and mark shortcuts.
  stage.focus({preventScroll:true});
  stage.scrollIntoView({block:'nearest'});
};
cutFrames.onkeydown = e => {
  if (e.altKey || e.metaKey || e.ctrlKey || e.shiftKey || e.isComposing) return;
  const next = e.key === 'ArrowLeft' ? e.target.previousElementSibling :
    e.key === 'ArrowRight' ? e.target.nextElementSibling :
    e.key === 'Home' ? cutFrames.firstElementChild : e.key === 'End' ? cutFrames.lastElementChild : undefined;
  if (next === undefined) return;
  e.preventDefault();
  next?.focus();
};

// Sheet positions use the gapless playback clock. Each image is
// independently resolved on the source clock, never at the exclusive end.
function favoriteStoryboardPlan() {
  const parts = [], samples = [];
  for (const {from, until, offset, end} of favoriteSequence()) {
    const first = storyboardPlan(from, from + 1);
    samples.push({...first.samples[0], at:offset, part:parts.length, from, until});
    parts.push({clip:first.parts[0].clip, start:offset, end});
  }
  return {from:0, until:parts.at(-1).end, parts, samples, collection:true};
}

function storyboardSheet({from, until, parts, samples, collection}) {
  const sheet = document.createElement('canvas'), tile = document.createElement('canvas');
  const width = 912, gap = 42, margin = 72, heading = 256, caption = collection ? 158 : 100;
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
  const accent = i => high ? '#fff' : sceneColors[i % sceneColors.length];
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
  text(collection ? '收藏分镜' : '选段分镜', margin+252, 80, 52, ink);
  const range = (a, b) => seconds(a) + ' – ' + seconds(b) + ' s';
  const timing = collection ? '原速连播 ' + seconds(until) + ' s' : range(from, until);
  text(timing, right, 80, cols === 1 ? 36 : 46, ink, 'right', true);
  const look = [track.skin, mode.selectedOptions[0].textContent, el('grid').textContent];
  if (high) look.push('高对比度');
  text(look.join('   ·   '), margin, 151, cols === 1 ? 28 : 34, muted);
  const details = collection ? samples.length + ' 个选段   ·   各取首帧' :
    (cols === 1 ? '' : '原速时间轴   ·   ') + seconds(until - from) + ' 秒   ·   ' + samples.length + ' 帧';
  text(details, right, 151, cols === 1 ? 28 : 34, muted, 'right');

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
    const mid = y+height+50;
    text('0'+(i+1), x+30, mid, 36, accent(part), 'left', true);
    ctx.fillStyle = rule;
    ctx.fillRect(x+96, mid-21, 2, 42);
    text(label, x+124, mid, 36, ink);
    if (collection) {
      const {from, until} = samples[i];
      text('连播 ' + seconds(at)+' s', x+width-30, mid, 34, accent(part), 'right', true);
      text('原片 ' + range(from, until), x+30, mid+60, 32, muted, 'left', true);
      text('时长 ' + seconds(until-from)+' s', x+width-30, mid+60, 32, muted, 'right', true);
    } else {
      text(seconds(at)+' s', x+width-30, mid, 34, muted, 'right', true);
    }
  });
  return sheet;
}

cutBoard.onclick = favoriteBoard.onclick = ({currentTarget:button}) => {
  if (button.disabled || button.hasAttribute('aria-disabled') || project.open || lineup.open) return;
  const collection = button === favoriteBoard;
  const {from, until} = cutBounds(), source = cutSource, list = favorites;
  const layout = mini ? 'mini' : compact ? 'compact' : 'wide';
  const subject = collection ? 'favorites-'+outputFavorites().length : from+'-'+until+'ms';
  const name = ['eva', track.skin, 'storyboard', subject, layout].join('-') + '.png';
  button.setAttribute('aria-disabled', 'true');
  updateAnimationButton();
  const message = collection ? favoriteStatus : el('cut-message');
  message.textContent = '正在生成分镜图…';
  const finish = blob => {
    button.removeAttribute('aria-disabled');
    updateAnimationButton();
    if (blob) download(blob, name);
    const current = cutBounds();
    if (source === cutSource && (collection ? list === favorites : current.from === from && current.until === until)) {
      const success = collection ? '已生成收藏分镜图，未包含收藏名称。' : '已生成选段分镜图。';
      message.textContent = blob ? success : '分镜图生成失败，请重试。';
      if (!collection) message.classList.toggle('error', !blob);
    }
  };
  try {
    storyboardSheet(collection ? favoriteStoryboardPlan() : storyboardPlan(from, until)).toBlob(finish);
  } catch {
    finish(null);
  }
};
