// Favorites belong to the same source clock as the selection. Store both
// resolved endpoints, even if the user left one of the time fields blank.
const favoriteLimit = 8;
const favoriteToggle = el('favorite-toggle'), favoriteBody = el('favorite-body');
const favoriteName = el('favorite-name'), favoriteSave = el('favorite-save');
const favoriteUpdate = el('favorite-update'), favoriteReview = el('favorite-review');
const favoriteTarget = el('favorite-target'), favoriteApply = el('favorite-apply');
const favoriteList = el('favorite-list'), favoriteStatus = el('favorite-status');
const favoritePart = el('favorite-part'), favoritePlay = el('favorite-play');
const favoritePick = el('favorite-pick'), favoriteAll = el('favorite-all'), favoriteNone = el('favorite-none');
const favoriteManage = el('favorite-manage'), favoriteSort = el('favorite-sort');
const favoriteUndo = el('favorite-undo'), favoriteRedo = el('favorite-redo');
favoriteUndo.prepend(icon('cut-undo'));
favoriteRedo.prepend(icon('cut-redo'));
const favoriteHistory = [];
let favorites = [], favoriteIndex = 0, arrangingFavorites = false;
const sourceOrder = (a, b) => a.fromMs - b.fromMs || a.untilMs - b.untilMs;

// A temporary filter over immutable entries. An empty selection must never
// fall back to the full list. Normal saves and edit history keep every entry.
let favoritePicks = null;
function outputFavorites() {
  return favoritePicks ? favorites.filter(item => favoritePicks.has(item)) : favorites;
}
favoritePick.onclick = () => {
  favoritePicks = favoritePicks ? null : new Set();
  updateAnimationButton();
};
favoriteAll.onclick = favoriteNone.onclick = ({currentTarget}) => {
  favoritePicks = currentTarget === favoriteAll ? new Set(favorites) : new Set();
  updateAnimationButton();
  (currentTarget === favoriteAll ? favoriteNone : favoriteAll).focus();
};

// Keep the list history separate from the selection's two time fields.
// Entries are immutable, so an edit only needs a new array and changed items.
function showFavoriteVersion(index) {
  favoriteIndex = index;
  favorites = favoriteHistory[index];
  if (!favorites.length) arrangingFavorites = false;
  renderFavorites();
  updateAnimationButton();
}
function editFavorites(items) {
  favoriteHistory.length = favoriteIndex + 1;
  favoriteHistory.push(items);
  if (favoriteHistory.length > cutHistoryLimit + 1) favoriteHistory.shift();
  showFavoriteVersion(favoriteHistory.length - 1);
}
function restoreFavorites(delta) {
  const focused = document.activeElement;
  const row = focused.closest('#favorite-list li');
  const index = [...favoriteList.children].indexOf(row);
  showFavoriteVersion(favoriteIndex + delta);
  favoriteStatus.textContent = (delta < 0 ? '已撤销' : '已重做') + '收藏编辑，共 ' + favorites.length + ' 条。';
  if (row) focusFavorite(index);
  else if (focused.disabled) (delta < 0 ? favoriteRedo : favoriteUndo).focus();
}
favoriteUndo.onclick = () => restoreFavorites(-1);
favoriteRedo.onclick = () => restoreFavorites(1);
favoriteManage.onclick = () => {
  arrangingFavorites = !arrangingFavorites;
  updateFavorites();
};
favoriteSort.onclick = () => {
  editFavorites(favorites.slice().sort(sourceOrder));
  favoriteStatus.textContent = '已按起点从早到晚排列。';
  favoriteUndo.focus();
};
function focusFavorite(index, direction) {
  const row = favoriteList.children[index] || favoriteList.lastElementChild;
  const move = direction && row?.querySelector('.' + direction);
  (move && !move.disabled ? move : row?.firstElementChild || favoriteToggle).focus();
}
function moveFavorite(index, delta, direction) {
  const next = index + delta;
  if (!favorites[next] || !arrangingFavorites || preview?.sequence) return;
  const items = favorites.slice();
  [items[index], items[next]] = [items[next], items[index]];
  editFavorites(items);
  focusFavorite(next, direction);
  favoriteStatus.textContent = '已移至第 ' + (next+1) + ' 条，共 ' + favorites.length + ' 条。';
}
el('cut-favorites').onkeydown = e => {
  if (e.defaultPrevented || e.isComposing || preview?.sequence ||
      !e.target.closest('#favorite-list, #favorite-tools, #favorite-toggle')) return;
  if (e.altKey) {
    const row = e.target.closest('#favorite-list li');
    const delta = e.key === 'ArrowUp' ? -1 : e.key === 'ArrowDown' ? 1 : 0;
    if (!row || !arrangingFavorites || !delta || e.ctrlKey || e.metaKey || e.shiftKey) return;
    e.preventDefault();
    if (!e.repeat) moveFavorite([...favoriteList.children].indexOf(row), delta);
    return;
  }
  if (e.ctrlKey === e.metaKey) return;
  const key = e.key.toLowerCase();
  const button = key === 'z' ? (e.shiftKey ? favoriteRedo : favoriteUndo) :
    key === 'y' && e.ctrlKey && !e.shiftKey ? favoriteRedo : null;
  if (!button || button.disabled) return;
  e.preventDefault();
  if (!e.repeat) button.click();
};
function validFavoriteName(name) {
  // Match the input's UTF-16 length limit. Preserve emoji and joined glyphs
  // while rejecting controls, bidi overrides and malformed Unicode.
  return typeof name === 'string' && name.length <= favoriteName.maxLength &&
    name === name.trim() && /[^\p{C}\p{Z}\p{M}]/u.test(name) &&
    !/[\p{Cc}\p{Cs}\p{Bidi_Control}\p{Zl}\p{Zp}]/u.test(name);
}
function validFavorites(items, length) {
  return Array.isArray(items) && items.length > 0 && items.length <= favoriteLimit &&
    items.every((item, i) => item && Object.keys(item).length === 3 &&
      ['name','fromMs','untilMs'].every(field => Object.hasOwn(item, field)) &&
      validFavoriteName(item.name) && Number.isSafeInteger(item.fromMs) &&
      Number.isSafeInteger(item.untilMs) && item.fromMs >= 0 &&
      item.fromMs < item.untilMs && item.untilMs <= length &&
      !items.slice(0, i).some(f => f.name === item.name ||
        (f.fromMs === item.fromMs && f.untilMs === item.untilMs)));
}
function expandFavorites(open) {
  favoriteToggle.setAttribute('aria-expanded', open);
  favoriteBody.hidden = !open;
}
favoriteToggle.onclick = () => expandFavorites(favoriteBody.hidden);

function matchingFavorite() {
  if (cutPreview.disabled) return;
  const {from, until} = cutBounds();
  return favorites.find(f => f.fromMs === from && f.untilMs === until);
}
function favoriteView() {
  return [track.skin, track.mode, compact, mini, high].join('/');
}
function updateFavorites() {
  el('cut-favorites').hidden = play.disabled;
  const current = matchingFavorite(), name = favoriteName.value.trim();
  const sequence = preview?.sequence;
  const arranging = arrangingFavorites && !sequence;
  const picking = !!favoritePicks, editing = !sequence && !picking;
  const locked = exporting?.button === favoriteExport || favoriteBoard.hasAttribute('aria-disabled');
  favoritePick.hidden = arranging || !!sequence;
  favoritePick.disabled = favoritePick.hidden || locked || !favorites.length;
  favoritePick.textContent = picking ? '退出挑选' : '挑选收藏';
  favoritePick.setAttribute('aria-pressed', picking);
  favoriteAll.hidden = favoriteNone.hidden = !picking || !!sequence;
  favoriteAll.disabled = favoriteAll.hidden || locked || favoritePicks.size === favorites.length;
  favoriteNone.disabled = favoriteNone.hidden || locked || !favoritePicks.size;
  el('favorite-tools').hidden = !editing || (!favorites.length && favoriteHistory.length < 2);
  favoriteManage.disabled = !editing || !favorites.length;
  favoriteManage.textContent = arranging ? '完成整理' : '整理收藏';
  favoriteManage.setAttribute('aria-pressed', arranging);
  favoriteSort.hidden = !arranging;
  favoriteSort.disabled = !arranging || !favorites.some((f, i) => i && sourceOrder(favorites[i-1], f) > 0);
  favoriteUndo.disabled = !editing || favoriteIndex === 0;
  favoriteRedo.disabled = !editing || favoriteIndex === favoriteHistory.length - 1;
  el('favorite-fields').hidden = arranging || picking;
  favoriteList.classList.toggle('arranging', arranging);
  const full = !current && favorites.length >= favoriteLimit;
  favoriteName.disabled = arranging || !editing || cutPreview.disabled || full;
  favoriteName.placeholder = current ? '新名称' : '名称（留空自动命名）';
  favoriteSave.textContent = current ? '重命名' : '收藏当前';
  favoriteUpdate.hidden = !favorites.length || !editing;
  favoriteUpdate.disabled = favoriteUpdate.hidden || arranging || cutPreview.disabled || !!current;
  const problem = sequence ? (picking ? '点名称跳转。退出预览后可重新挑选。' : '点名称跳转。退出预览后可编辑收藏。') :
    picking ? '按列表顺序输出。另存工程只保留勾选的收藏和名称，「保存当前工程」仍保留全部。' :
    arranging ? '用箭头调整顺序，或聚焦条目后按 Alt + ↑ / ↓。' :
    cutPreview.disabled ? '请先选取有效时间段。' :
    full ? '已达收藏上限，可更新已有收藏或先移除一条。' :
    name && !validFavoriteName(name) ? '请输入有效的单行名称。' :
    favorites.some(f => f !== current && f.name === name) ? '名称已用，请换一个。' : '';
  favoriteSave.disabled = !!problem || !!current && (!name || name === current.name);
  const hint = problem || '点名称恢复。换时间轴会清空，请先保存工程。';
  if (favoriteStatus.textContent !== hint) favoriteStatus.textContent = hint;
  const view = favoriteView();
  if (favoriteReview.open) {
    if (!sameFavoriteEdit()) closeFavoriteReview();
    else if (favoriteEdit.view !== view) showFavoriteEdit(view);
  }
  for (const [i, item] of favorites.entries()) {
    const row = favoriteList.children[i], button = row.firstElementChild;
    row.hidden = !!sequence && picking && !favoritePicks.has(item);
    row.lastElementChild.hidden = picking;
    row.lastElementChild.disabled = !editing;
    button.disabled = row.hidden || (picking && locked && !sequence);
    if (picking && !sequence) button.setAttribute('aria-pressed', favoritePicks.has(item));
    else button.removeAttribute('aria-pressed');
    for (const move of row.querySelectorAll('.up,.down')) move.hidden = !arranging;
    if ((arranging || (picking && !sequence)) && button.dataset.view !== view) {
      button.querySelector('canvas')?.remove();
      button.prepend(favoriteThumbnail(item.fromMs));
      button.dataset.view = view;
    }
    button.title = sequence ? '跳至收藏' : picking ? '选择收藏' : '恢复选段';
    button.setAttribute('aria-label', button.title + ' ' + item.name + '，' + button.lastElementChild.textContent);
    if (editing && item === current) button.setAttribute('aria-current', 'true');
    else button.removeAttribute('aria-current');
  }
  if (sequence) selectFavoritePart();
}
function restoreFavorite(item) {
  favoriteName.value = '';
  if (item === matchingFavorite() && cutStart.value && cutEnd.value) return updateFavorites();
  editCut(seconds(item.fromMs), seconds(item.untilMs));
}
function renderFavorites() {
  favoriteList.replaceChildren();
  el('favorite-count').textContent = '当前时间轴 · ' + favorites.length + ' / ' + favoriteLimit;
  for (const [i, item] of favorites.entries()) {
    const row = document.createElement('li'), restore = document.createElement('button');
    const name = document.createElement('bdi'), time = document.createElement('small');
    name.textContent = item.name;
    time.textContent = favoriteRange(item.fromMs, item.untilMs);
    restore.append(name, time);
    restore.onclick = () => {
      if (preview?.sequence) {
        jumpFavorite(outputFavorites().indexOf(item));
        stage.focus();
      } else if (favoritePicks) {
        if (!favoritePicks.delete(item)) favoritePicks.add(item);
        updateAnimationButton();
      } else restoreFavorite(item);
    };
    row.append(restore);
    for (const [direction, delta, label] of [['up',-1,'上移'], ['down',1,'下移']]) {
      const move = document.createElement('button');
      move.className = direction;
      move.title = label;
      move.setAttribute('aria-label', label + ' ' + item.name);
      move.setAttribute('aria-keyshortcuts', delta < 0 ? 'Alt+ArrowUp' : 'Alt+ArrowDown');
      move.disabled = !favorites[i + delta];
      move.append(icon(direction));
      move.onclick = () => moveFavorite(i, delta, direction);
      row.append(move);
    }
    const remove = document.createElement('button');
    remove.append(icon('remove'));
    remove.title = '移除收藏';
    remove.setAttribute('aria-label', '移除收藏 ' + item.name);
    remove.onclick = () => {
      editFavorites(favorites.filter(f => f !== item));
      favoriteStatus.textContent = '已移除，可用「撤销收藏」恢复。';
      focusFavorite(i);
    };
    row.append(remove);
    favoriteList.append(row);
  }
}
function resetFavorites(items = []) {
  favoriteHistory.length = 0;
  favoriteHistory.push(items);
  favoriteIndex = 0;
  arrangingFavorites = false;
  favoritePicks = null;
  favorites = items;
  favoritePart.replaceChildren();
  favoriteName.value = '';
  expandFavorites(items.length > 0);
  renderFavorites();
}
favoriteName.oninput = updateFavorites;
favoriteName.onkeydown = e => {
  if (e.key !== 'Enter' || e.isComposing) return;
  e.preventDefault();
  if (!e.repeat) favoriteSave.click();
};
favoriteSave.onclick = () => {
  const typing = document.activeElement === favoriteName;
  const current = matchingFavorite(), {from, until} = cutBounds();
  let name = favoriteName.value.trim();
  if (!name) {
    let i = 1;
    while (favorites.some(f => f.name === '选段 ' + i)) i++;
    name = '选段 ' + i;
  }
  favoriteName.value = '';
  editFavorites(current ? favorites.map(f => f === current ? {...f, name} : f) :
    [...favorites, {name, fromMs:from, untilMs:until}]);
  if (!typing) favoriteList.querySelector('[aria-current]').focus();
};

function favoriteThumbnail(from) {
  const {parts, samples} = storyboardPlan(from, from + 1);
  return stageThumbnail(samples[0].indices, parts[0].clip.bg);
}
function favoriteRange(from, until) {
  return seconds(from) + ' – ' + seconds(until) + ' s';
}
function showFavoriteRange(id, label, from, until) {
  const title = document.createElement('strong'), time = document.createElement('small');
  const duration = document.createElement('small');
  title.textContent = label;
  time.textContent = favoriteRange(from, until);
  duration.textContent = '时长 ' + seconds(until - from) + ' 秒';
  el(id).replaceChildren(favoriteThumbnail(from), title, time, duration);
}

// Confirm only the reviewed list version and resolved source range. The
// list can be reset while the dialog is open, e.g. by reduced motion.
let favoriteEdit;
function sameFavoriteEdit() {
  const {from, until} = cutBounds();
  return !favoriteUpdate.disabled && favoriteEdit?.items === favorites &&
    favoriteEdit.from === from && favoriteEdit.until === until;
}
function closeFavoriteReview() {
  favoriteReview.close();
  favoriteEdit = null;
  favoriteTarget.replaceChildren();
  el('favorite-old').replaceChildren();
  el('favorite-new').replaceChildren();
  favoriteApply.disabled = true;
}
function showFavoriteEdit(view) {
  const {from, until} = favoriteEdit;
  favoriteEdit.view = view;
  favoriteTarget.onchange();
  showFavoriteRange('favorite-new', '新选段', from, until);
}
favoriteUpdate.onclick = () => {
  const {from, until} = cutBounds();
  favoriteEdit = {items:favorites, from, until};
  favoriteTarget.replaceChildren(new Option('选择要更新的收藏', ''));
  for (const [i, item] of favorites.entries()) {
    favoriteTarget.add(new Option((i+1) + ' · ' + item.name, i));
  }
  showFavoriteEdit(favoriteView());
  favoriteReview.showModal();
};
favoriteTarget.onchange = () => {
  const item = favorites[favoriteTarget.selectedIndex - 1];
  favoriteEdit.target = item;
  favoriteApply.disabled = !item;
  if (item) showFavoriteRange('favorite-old', '原收藏', item.fromMs, item.untilMs);
  else el('favorite-old').textContent = '选择收藏后对比';
};
favoriteReview.oncancel = el('favorite-cancel').onclick = closeFavoriteReview;
favoriteApply.onclick = () => {
  const index = favoriteTarget.selectedIndex - 1;
  if (!sameFavoriteEdit() || favorites[index] !== favoriteEdit.target) return closeFavoriteReview();
  const {from, until} = favoriteEdit;
  closeFavoriteReview();
  editFavorites(favorites.map((item, i) => i === index ? {...item, fromMs:from, untilMs:until} : item));
  favoriteStatus.textContent = '已更新第 ' + (index+1) + ' 条，可用「撤销收藏」恢复。';
  focusFavorite(index);
};

// One timeline for playback and the printable sheet. Keep private labels
// out of the export plan, including when a favorite jumps back in time.
function favoriteSequence() {
  let end = 0;
  return outputFavorites().map(({fromMs:from, untilMs:until}) => {
    const offset = end;
    end += until - from;
    return {from, until, offset, end};
  });
}
favoritePlay.onclick = () => {
  const items = outputFavorites();
  if (!items.length || play.disabled) return;
  favoritePart.replaceChildren();
  for (const [index, {name}] of items.entries()) {
    favoritePart.add(new Option((index+1) + ' / ' + items.length + ' · ' + name, index));
  }
  startPreview(favoriteSequence());
};
function selectFavoritePart() {
  const {index, sequence} = preview;
  favoritePart.selectedIndex = index;
  el('favorite-prev').disabled = index === 0;
  el('favorite-next').disabled = index === sequence.length - 1;
  const current = outputFavorites()[index];
  for (const [i, row] of [...favoriteList.children].entries()) {
    if (favorites[i] === current) row.firstElementChild.setAttribute('aria-current', 'true');
    else row.firstElementChild.removeAttribute('aria-current');
  }
}
function jumpFavorite(index) {
  const item = preview?.sequence?.[index];
  if (item) seekPreviewOffset(item.offset, playing);
}
favoritePart.onchange = () => jumpFavorite(favoritePart.selectedIndex);
el('favorite-prev').onclick = () => jumpFavorite(preview.index - 1);
el('favorite-next').onclick = () => jumpFavorite(preview.index + 1);
