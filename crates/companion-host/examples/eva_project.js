// A project records source positions, never browser storage, rendered frames
// or a command to start playing. Preview and comparison are temporary views.
const projectFile = el('project-file'), projectStatus = el('project-status');
const saveProject = el('save-project'), applyProject = el('apply-project');
const favoriteProject = el('favorite-project');
const projectFormat = 'eva-project/v1', favoritesFormat = 'eva-project/v2';
const projectFields = ['format','group','key','skin','mode','layout','highContrast',
  'speed','loop','scenes','playlist','positionMs','fromMs','untilMs'];
let pendingProject = null, projectRevision = 0, resumeProject = false;

function currentProject() {
  if (!cutStart.validity.valid || !cutEnd.validity.valid) throw Error('请先修正选段时间再保存。');
  const {from, until} = cutBounds();
  // Don't round across the end of the last visible frame.
  return projectData(favorites, key, Math.floor(elapsed), cutStart.value ? from : null,
    cutEnd.value ? until : null);
}

function projectData(items, key, positionMs, fromMs, untilMs) {
  if (mode.value !== track.mode) throw Error('当前画面已冻结。请重新选择片段后再保存。');
  return {
    format:items.length ? favoritesFormat : projectFormat,
    group, key, skin:skin.value, mode:mode.value, layout, highContrast:high,
    speed:rate, loop:loop.getAttribute('aria-pressed') === 'true',
    scenes:program?.map(scene => scene.id) ?? [], playlist:playlist.slice(),
    positionMs, fromMs, untilMs,
    ...(items.length ? {favorites:items.map(item => ({...item}))} : {})
  };
}

// Resolve the proposed timeline without touching any live control. Positions
// are clip-relative. Marks are absolute on the proposed program, if present.
function checkProject(data) {
  if (Array.isArray(data) && data[0] === orderFormat) throw Error('这是节目单，请在「节目单」中导入。');
  const savedCuts = data?.format === favoritesFormat;
  const fields = savedCuts ? [...projectFields, 'favorites'] : projectFields;
  if ((!savedCuts && data?.format !== projectFormat) || Object.keys(data).length !== fields.length ||
      !fields.every(field => Object.hasOwn(data, field))) {
    throw Error('工程格式或版本不受支持。');
  }
  const {group, key, skin, mode:motion, layout, speed, scenes, positionMs, fromMs, untilMs} = data;
  if (typeof group !== 'string' || !Object.hasOwn(groups, group) ||
      typeof key !== 'string' || !Object.hasOwn(groups[group], key) || !skins.includes(skin) ||
      !['Full','Calm','Static'].includes(motion) || !['auto','wide','compact','mini'].includes(layout) ||
      (group === 'choices' && layout === 'mini') || ![.5,1,1.5,2].includes(speed) ||
      typeof data.highContrast !== 'boolean' || typeof data.loop !== 'boolean') {
    throw Error('无法识别工程中的片段、画面或播放设置。');
  }
  checkOrder(scenes, true);
  checkOrder(data.playlist, true);
  const clip = clips(group).find(t => t.key === key && t.skin === skin && t.mode === motion);
  const duration = clip.frames.at(-1)[0];
  const still = motion === 'Static' || (clip.frames.length === 1 && !clip.steps);
  if (scenes.length && (group !== 'choices' || !scenes.includes(key) || still)) {
    throw Error('当前片段与连播顺序不匹配。');
  }
  const program = scenes.length ? makeProgram(scenes, skin, motion) : null;
  const length = program ? program.at(-1).end : duration;
  const valid = (ms, end) => Number.isSafeInteger(ms) && ms >= 0 && ms <= end;
  if (!valid(positionMs, duration)) throw Error('播放位置超出片段范围。');
  if ((fromMs !== null || untilMs !== null) && (still || !valid(fromMs ?? 0, length) ||
      !valid(untilMs ?? length, length) || (fromMs ?? 0) >= (untilMs ?? length))) {
    throw Error('选段时间无效，请检查起点和终点。');
  }
  if (savedCuts && (still || !validFavorites(data.favorites, length))) {
    throw Error('选段收藏无效，请检查名称、时间和数量。');
  }
  if (mode.disabled && motion !== 'Static') throw Error('系统已减少动态效果，目前只能恢复静态工程。');
  return {...data, program, length};
}

const projectSeconds = ms => (ms/1000).toFixed(3);
function describeProject(p) {
  const category = {choices:'表情舞台', states:'常驻状态', moves:'小动作', stories:'任务过程'};
  const labels = ids => ids.map(id => names[id]).join(' → ') || '无';
  const motion = {Full:'完整', Calm:'轻柔', Static:'静态'};
  const size = {auto:'自动', wide:'宽屏', compact:'紧凑', mini:'迷你'};
  el('project-clip').textContent = [category[p.group], groups[p.group][p.key],
    '段内 ' + projectSeconds(p.positionMs) + ' 秒'].join(' · ');
  el('project-look').textContent = [p.skin, motion[p.mode], size[p.layout],
    p.highContrast ? '高对比度' : '原色'].join(' · ');
  el('project-play').textContent = p.speed + '× · ' + (p.loop ? '循环' : '播放一次');
  el('project-cut').textContent = p.fromMs === null && p.untilMs === null ? '无' :
    (p.program ? '全程 ' : '本段 ') + projectSeconds(p.fromMs ?? 0) + ' – ' +
    projectSeconds(p.untilMs ?? p.length) + ' 秒';
  el('project-favorites').textContent = p.favorites?.map(f => f.name).join(' · ') || '无';
  el('project-order').textContent = labels(p.scenes);
  el('project-playlist').textContent = p.scenes.length && p.playlist.join() === p.scenes.join()
    ? '同当前连播' : labels(p.playlist);
}

function projectMessage(message, candidate = null, error = false) {
  pendingProject = candidate;
  el('project-warning').hidden = !candidate;
  applyProject.disabled = el('project-preview').hidden = !candidate;
  projectStatus.textContent = message;
  projectStatus.classList.toggle('error', error);
}
saveProject.prepend(icon('save'));
favoriteProject.prepend(icon('save'));
el('open-project').prepend(icon('open-order'));
projects.onclick = () => {
  if (editor.open || lineup.open || project.open || projects.disabled) return;
  resumeProject = playing;
  if (playing) play.click();
  projectRevision++;
  projectMessage('');
  const status = el('project-save-status');
  status.classList.remove('error');
  status.textContent = preview ? '将保存选段标记和当前画面在原时间轴上的位置。' : '';
  try {
    checkProject(currentProject());
    saveProject.disabled = false;
  } catch (error) {
    saveProject.disabled = true;
    status.classList.add('error');
    status.textContent = error.message;
  }
  project.showModal();
  el('project-body').scrollTop = 0;
};
function downloadProject(data, filename, status) {
  checkProject(data);
  const raw = JSON.stringify(data) + '\n';
  download(new Blob([raw], {type:'application/json'}), filename);
  status.textContent = '已生成 ' + filename + '。';
}
saveProject.onclick = () => downloadProject(currentProject(), 'eva-project.json', el('project-save-status'));
favoriteProject.onclick = () => {
  if (favoriteProject.disabled || !favoritePicks?.size) return;
  const items = outputFavorites();
  // Open the copy at the first picked range. Marks use the whole source
  // timeline, while positionMs is relative to the containing scene.
  const {fromMs, untilMs} = items[0];
  const scene = program?.find(item => fromMs < item.end);
  try {
    const copy = projectData(items, scene?.id ?? key, fromMs - (scene?.start ?? 0), fromMs, untilMs);
    downloadProject(copy, 'eva-selected-project.json', favoriteStatus);
  } catch (error) {
    favoriteStatus.textContent = error.message;
  }
};
el('open-project').onclick = () => projectFile.click();
projectFile.onchange = async () => {
  const file = projectFile.files[0];
  projectFile.value = '';
  if (!file || !project.open) return;
  const revision = ++projectRevision;
  const current = () => project.open && revision === projectRevision;
  projectMessage('正在读取工程…');
  try {
    const data = await readStageFile(file);
    if (!current()) return;
    const candidate = checkProject(data);
    describeProject(candidate);
    projectMessage('请核对即将恢复的工程。', candidate);
  } catch (error) {
    if (current()) projectMessage(error.message, null, true);
  }
};
project.oncancel = el('cancel-project').onclick = event => {
  event.preventDefault();
  project.close();
  if (resumeProject && !play.disabled && !preview?.ended && elapsed < duration) play.click();
};
applyProject.onclick = () => {
  const p = pendingProject;
  if (!p || !project.open || projects.disabled || (mode.disabled && p.mode !== 'Static')) return;
  project.close();
  skin.value = p.skin;
  mode.value = p.mode;
  layout = p.layout;
  high = p.highContrast;
  rate = p.speed;
  speed.value = rate;
  loop.setAttribute('aria-pressed', p.loop);
  playlist = p.playlist;
  selectGroup(p.group, p);
  cutStart.value = p.fromMs === null ? '' : projectSeconds(p.fromMs);
  cutEnd.value = p.untilMs === null ? '' : projectSeconds(p.untilMs);
  resetCutHistory();
  resetFavorites(p.favorites);
  el('cut').open = p.fromMs !== null || p.untilMs !== null || favorites.length > 0;
  updateAnimationButton();
  stage.focus();
};
