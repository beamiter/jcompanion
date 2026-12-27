// Favorites belong to the same source clock as the selection. Store both
// resolved endpoints, even if the user left one of the time fields blank.
const favoriteLimit = 8;
const favoriteToggle = el('favorite-toggle'), favoriteBody = el('favorite-body');
const favoriteName = el('favorite-name'), favoriteSave = el('favorite-save');
const favoriteList = el('favorite-list'), favoriteStatus = el('favorite-status');
let favorites = [];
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
function updateFavorites() {
  el('cut-favorites').hidden = play.disabled;
  const current = matchingFavorite(), name = favoriteName.value.trim();
  const full = !current && favorites.length >= favoriteLimit;
  favoriteName.disabled = cutPreview.disabled || full;
  favoriteName.placeholder = current ? '新名称' : '名称（留空自动命名）';
  favoriteSave.textContent = current ? '重命名' : '收藏当前';
  const problem = cutPreview.disabled ? '请先选取有效时间段。' :
    full ? '已达收藏上限，请先移除一条。' :
    name && !validFavoriteName(name) ? '请输入有效的单行名称。' :
    favorites.some(f => f !== current && f.name === name) ? '名称已用，请换一个。' : '';
  favoriteSave.disabled = !!problem || !!current && (!name || name === current.name);
  const hint = problem || '点名称恢复。换时间轴会清空，请先保存工程。';
  if (favoriteStatus.textContent !== hint) favoriteStatus.textContent = hint;
  for (const [i, item] of favorites.entries()) {
    const button = favoriteList.children[i].firstElementChild;
    if (item === current) button.setAttribute('aria-current', 'true');
    else button.removeAttribute('aria-current');
  }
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
    time.textContent = seconds(item.fromMs) + ' – ' + seconds(item.untilMs) + ' s';
    restore.append(name, time);
    restore.title = '恢复选段';
    restore.setAttribute('aria-label', '恢复选段 ' + item.name + '，' + time.textContent);
    restore.onclick = () => restoreFavorite(item);
    const remove = document.createElement('button');
    remove.append(icon('remove'));
    remove.title = '移除收藏';
    remove.setAttribute('aria-label', '移除收藏 ' + item.name);
    remove.onclick = () => {
      favorites.splice(i, 1);
      renderFavorites();
      updateFavorites();
      const next = favoriteList.children[i] || favoriteList.lastElementChild;
      (next?.firstElementChild || favoriteToggle).focus();
    };
    row.append(restore, remove);
    favoriteList.append(row);
  }
}
function resetFavorites(items = []) {
  favorites = items;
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
  if (current) current.name = name;
  else favorites.push({name, fromMs:from, untilMs:until});
  favoriteName.value = '';
  renderFavorites();
  updateFavorites();
  if (!typing) favoriteList.querySelector('[aria-current]').focus();
};
