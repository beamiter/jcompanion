// Loaded after the Rust example's script by check_eva_stage.py.
try {
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const press = (target, key, modifiers = {}) => target.dispatchEvent(
    new KeyboardEvent('keydown', {key, cancelable: true, bubbles: true, ...modifiers})
  );
  const fitInside = (node, box) => {
    const a = node.getBoundingClientRect(), b = box.getBoundingClientRect();
    check(a.width > 0 && a.height > 0 && a.left >= b.left - 1 && a.top >= b.top - 1 &&
      a.right <= b.right + 1 && a.bottom <= b.bottom + 1, 'clipped ' + key + ' / ' + layout);
  };
  const seek = ms => { scrub.value = ms; scrub.oninput(); };
  const marker = {running:'[RUN ', review:'[REVIEW?]', success:'[OK +]', failed:'[FAIL !]'};
  check(skins.length === 8 && tracks.length === 288 && sequences.length === 96 &&
    residents.length === 336 && key === 'paper_plane', 'content inventory');
  let count = 0;
  for (const [tab, items] of [['show','choices'], ['daily','states'], ['motion','moves'], ['story','stories']]) {
    el(tab).click();
    check(el('tiny').hidden === (tab === 'show'), 'miniature availability');
    for (const name of skins) for (const speed of ['Static','Calm','Full']) {
      skin.value = name;
      mode.value = speed;
      for (const option of el(items).children) {
        option.click();
        check(track.key === option.value && track.mode === speed && track.skin === name, 'selection');
        check(el('stage-choices').hidden === (tab !== 'show'), 'program visibility');
        check(all.disabled === (daily || play.disabled) && el('edit').disabled === all.disabled, 'program availability');
        if (playing) play.click();
        const projectClip = checkProject(currentProject());
        check(projectClip.key === key && projectClip.length === duration &&
          projectClip.positionMs === Math.floor(elapsed), 'saved source timeline');
        if (speed === 'Static') check(!playing && play.disabled, 'static autoplay');
        check(markStart.disabled === play.disabled && cutEnd.disabled === play.disabled &&
          cutPreview.disabled && cutBoard.disabled && cutExport.disabled && cutClear.disabled && cutUndo.disabled &&
          cutRedo.disabled && cutNav.hidden && !cutFrames.childElementCount &&
          favoriteUndo.disabled && favoriteRedo.disabled && el('favorite-tools').hidden &&
          el('cut-shift').hidden && cutStep.disabled && favoriteSave.disabled && favoriteUpdate.hidden &&
          el('cut-favorites').hidden === play.disabled && !favorites.length &&
          favoritePlay.disabled && favoriteBoard.disabled && favoriteExport.disabled &&
          el('favorite-nav').hidden, 'initial cut controls');
        for (const instructions of [el('help').textContent, stage.getAttribute('aria-label')]) {
          check(instructions.includes('空格') === !play.disabled &&
            instructions.includes('方向键') === !scrub.disabled, 'stale keyboard hints');
        }
        if (!scrub.disabled) seek(duration * .4);
        const at = elapsed;
        for (const button of el('layout').children) {
          if (button.hidden) continue;
          button.click();
          check(at === elapsed, 'resize restarted the clock');
          const plan = animationPlan([track], mini ? 3 : compact ? 2 : 1, high);
          check(plan.reduce((n, f) => n + f.delay, 0) === track.frames.at(-1)[0] &&
            plan.every((f, i) => f.delay > 0 && f.delay <= 65535 && f.id !== plan[i-1]?.id),
            'animation timing or duplicate frame ' + key + ' / ' + layout);
          check(animation.disabled === (play.disabled || plan.length === 1 || !window.CompressionStream),
            'animation export availability');
          const [w,h] = daily ? mini ? [9,4] : compact ? [16,6] : [40,22]
                              : compact ? [44,20] : [72,27];
          if (!play.disabled) {
            // The comparison clock can include a longer hold for Night.
            const sourceEnd = track.frames.at(-1)[0];
            const board = storyboardPlan(0, sourceEnd);
            check(board.samples.length === 6 && board.samples[0].at === 0 &&
              board.samples.at(-1).at === sourceEnd-1 && board.samples.every(sample =>
                sample.indices.length === h && gridColumns(sample.indices[0]) === w &&
                sample.label.startsWith(title())), 'storyboard source and grid');
          }
          const lines = art.textContent.split('\n');
          check(lines.length === h && lines.every(row => row.length === w), 'grid');
          fitInside(art, stage);
          if (marker[key]) check(lines[compact ? 0 : 1].includes(marker[key]), 'receipt');
          const first = art.firstElementChild.firstElementChild;
          draw();
          check(art.firstElementChild.firstElementChild === first, 'line reuse');
          if (track.steps) {
            for (const step of el('steps').children) {
              step.click();
              check(!playing && step.getAttribute('aria-current') === 'step', 'story step');
            }
            seek(at);
          }
          // Each lineup covers every skin. Inspect it once per grid for
          // every scene and speed, including a paused frame and a hold.
          if (name !== skins[0]) continue;
          el('compare').click();
          check(lineup.open && portraits.children.length === 8, 'lineup');
          check(lineup.scrollWidth <= lineup.clientWidth + 1, 'lineup overflow');
          fitInside(comparePNG, lineup);
          fitInside(compareAnimation, lineup);
          fitInside(comparison, lineup);
          check(!comparePNG.disabled && comparison.clientWidth >= 80, 'comparison controls');
          check(elapsed === at && !playing && comparison.disabled === scrub.disabled, 'shared clock');
          const column = mini ? 3 : compact ? 2 : 1;
          const sheet = lineupPlan(tiles.map(t => t.clip), column);
          const still = tiles.every(({clip}) => clip.frames.every(f => f[column] === clip.frames[0][column]));
          check(compareAnimation.disabled === (play.disabled || still || !window.CompressionStream),
            'comparison animation availability');
          check(sheet.reduce((ms, frame) => ms + frame.delay, 0) === duration &&
            sheet.every(frame => frame.portraits.length === 8 && frame.delay > 0 && frame.delay <= 65535),
            'comparison animation duration');
          for (const {clip, tile, drawing} of tiles) {
            fitInside(drawing, tile);
            const frame = clip.frames.find(f => f[0] > at) || clip.frames.at(-1);
            const expected = grids[frame[mini ? 3 : compact ? 2 : 1]]
              .map(index => rows[index].map(run => runs[run][0]).join('')).join('\n');
            check(drawing.textContent === expected, 'mismatched skin ' + clip.skin);
          }
          el('dismiss').click();
          check(!lineup.open && elapsed === at, 'close lineup');
        }
        count++;
      }
    }
  }
  check(document.body.scrollWidth <= innerWidth, 'page overflow');
  check(pngChunk('IEND').slice(-4).join(',') === '174,66,96,130', 'PNG checksum');
  skin.selectedIndex = 0;
  mode.value = 'Full';
  el('motion').click();
  seek(500);
  const shortDuration = duration;
  el('compare').click();
  check(duration > shortDuration, 'night clip must finish');
  seek(shortDuration + 1);
  check(draw() > elapsed, 'no busy loop after shorter clip ends');
  const compressor = window.CompressionStream;
  try {
    window.CompressionStream = undefined;
    updateAnimationButton();
    check(compareAnimation.disabled && animation.disabled && cutExport.disabled && !comparePNG.disabled, 'no compression');
  } finally {
    window.CompressionStream = compressor;
    updateAnimationButton();
  }
  el('dismiss').click();
  el('show').click();
  el('layout').children[0].click();
  seek(0);
  fitInside(projects, document.querySelector('main > header'));
  projects.click();
  check(project.open && !playing && applyProject.disabled && !saveProject.disabled &&
    project.scrollWidth === project.clientWidth, 'project dialog');
  for (const id of ['open-project','save-project','cancel-project','apply-project']) fitInside(el(id), project);
  el('cancel-project').click();
  check(!project.open && !playing && elapsed === 0, 'close paused project');
  press(stage, 'f');
  const player = stage.closest('article');
  const checkView = () => {
    check(viewing() && document.activeElement === stage && player.clientWidth === innerWidth &&
      player.clientHeight === innerHeight && player.scrollHeight === player.clientHeight &&
      player.scrollWidth === player.clientWidth, 'focus view does not fit');
    fitInside(view, player);
    fitInside(art, stage);
    fitInside(scrub, player);
  };
  checkView();
  press(stage, 'i');
  check(!cutStart.value && !el('cut').open, 'hidden cut editing');
  press(stage, 'ArrowRight');
  view.click();
  check(!viewing() && !playing && elapsed === 120 && document.activeElement === stage, 'restore stage');
  press(stage, 'i');
  press(stage, 'ArrowRight');
  press(stage, 'o');
  check(cutStart.value === '0.120' && cutEnd.value === '0.240' && el('cut').open, 'cut shortcuts');
  check(press(cutEnd, 'z', {ctrlKey:true}) && press(stage, 'z', {ctrlKey:true, isComposing:true}) &&
    cutEnd.value === '0.240', 'leave text undo and composition alone');
  check(!press(stage, 'z', {ctrlKey:true}) && !cutEnd.value && cutStart.value === '0.120' &&
    !cutRedo.disabled && document.activeElement === stage, 'undo out point from stage');
  press(stage, 'z', {metaKey:true});
  check(cutUndo.disabled && cutClear.disabled && elapsed === 240, 'undo in point');
  press(stage, 'Z', {shiftKey:true, metaKey:true});
  press(stage, 'y', {ctrlKey:true});
  check(cutRedo.disabled && cutStart.value === '0.120' && cutEnd.value === '0.240', 'redo cut');
  view.click();
  check(press(stage, 'z', {ctrlKey:true}) && cutEnd.value === '0.240', 'hidden history');
  view.click();
  cutClear.click();
  cutUndo.click();
  check(cutStart.value === '0.120' && cutEnd.value === '0.240', 'undo clear together');
  cutRedo.click();
  seek(0);
  press(stage, 'ArrowRight');
  check(elapsed === 120, 'paper frame');
  el('prev').click();
  check(!playing && elapsed === 0, 'previous frame');
  el('next').click();
  speed.value = '2';
  speed.onchange();
  check(!playing && elapsed === 120 && position(start+100) === 200, 'paused playback speed');
  loop.click();
  check(position(start + duration/2 + 60) === 120, 'loop at double speed');
  loop.click();
  check(position(start + duration) === duration, 'play once');
  speed.value = '1';
  speed.onchange();
  el('cut').open = true;
  for (const control of [cutStart, cutEnd, markStart, markEnd, cutUndo, cutRedo, cutPreview, cutClear, cutBoard, cutExport]) fitInside(control, el('cut'));
  seek(120);
  markStart.click();
  check(cutStart.value === '0.120' && cutEnd.value === '' && !cutClear.disabled, 'open ended cut');
  for (const control of [cutBand, cutStep, cutLeft, cutRight]) fitInside(control, el('cut'));
  const openMark = cutIndex;
  favoriteToggle.click();
  favoriteSave.click();
  check(favorites.length === 1 && favorites[0].name === '选段 1' && favorites[0].fromMs === 120 &&
    favorites[0].untilMs === 6000 && !cutEnd.value && cutIndex === openMark &&
    favoriteSave.disabled && favoriteUpdate.disabled,
    'favorite resolves open endpoint without touching marks or history');
  favoritePlay.click();
  press(stage, 'Home');
  check(!program && preview.sequence.length === 1 && scrub.max === '5880' &&
    el('favorite-prev').disabled && el('favorite-next').disabled && elapsed === 120,
    'single favorite needs no program');
  press(stage, 'Escape');
  for (const control of [favoriteToggle, favoriteName, favoriteSave, favoriteUpdate, ...favoriteList.querySelectorAll('button:not([hidden])')]) {
    fitInside(control, el('cut'));
  }
  favoriteList.querySelector('button').click();
  check(cutIndex === openMark + 1 && cutEnd.value === '6.000', 'recover concrete endpoints');
  cutUndo.click();
  check(!cutLeft.disabled && cutRight.disabled && cutBand.tabIndex === 0 &&
    cutBand.getAttribute('aria-valuemax') === '120', 'open end uses the full source duration');
  check(!press(cutBand, 'End') && press(cutBand, 'ArrowLeft', {ctrlKey:true}) &&
    cutIndex === openMark && !cutEnd.value, 'no-op keeps blank endpoint');
  cutLeft.click();
  check(cutStart.value === '0.020' && cutBounds().until === cutLength - 100 &&
    cutIndex === openMark + 1 && elapsed === 120, 'move both marks in one edit');
  cutLeft.click();
  check(cutLeft.disabled && !cutRight.disabled && cutStart.value === '0.000' &&
    cutBounds().until === cutLength - 120, 'partial step at the left edge');
  cutUndo.click();
  cutUndo.click();
  check(cutStart.value === '0.120' && !cutEnd.value, 'undo recovers blank endpoint');
  seek(240);
  markEnd.click();
  check(!cutPreview.disabled && !cutBoard.disabled && cutExport.disabled, 'exclusive end includes only one frame');
  check(!cutNav.hidden && cutFrames.childElementCount === 6, 'held poses can still be navigated');
  const marked = cutIndex;
  favoriteSave.click();
  check(!favoriteList.querySelector('canvas'), 'no thumbnails until arranging');
  favoriteManage.click();
  const favoriteRows = [...favoriteList.children];
  for (const control of [favoriteManage, favoriteSort, favoriteUndo, favoriteRedo,
    ...favoriteList.querySelectorAll('canvas, button')]) fitInside(control, el('cut'));
  check(favoriteRows[0].querySelector('.up').disabled && favoriteRows[1].querySelector('.down').disabled &&
    !favoriteSort.disabled && favoriteName.disabled && !favoriteUndo.disabled, 'order controls at bounds');
  const still = favoriteRows[1].querySelector('canvas');
  check(still.toDataURL() === cutFrames.querySelector('canvas').toDataURL(), 'first source frame in favorite row');
  contrast.click();
  check(still !== favoriteRows[1].querySelector('canvas'), 'refresh favorite image with palette');
  contrast.click();
  favoriteSort.click();
  check(favorites[0].untilMs === 240 && favorites[1].untilMs === 6000 && favoriteSort.disabled,
    'sort equal starts by end');
  favoriteUndo.click();
  check(favorites[0].untilMs === 6000 && favorites[1].untilMs === 240, 'undo sorting as one step');
  favoriteManage.click();
  favoriteUndo.click();
  check(favorites.length === 1 && !favoriteRedo.disabled && cutIndex === marked && elapsed === 240,
    'undoing a favorite does not touch marks or playhead');
  cutFrames.lastElementChild.click();
  check(!playing && elapsed === 239 && scrub.value === '239' && cutIndex === marked, 'jump inside a single frame');
  seek(119);
  markEnd.click();
  check(cutPreview.disabled && cutBoard.disabled && cutExport.disabled && favoriteUpdate.disabled &&
    !animation.disabled === !!window.CompressionStream, 'reversed cut');
  check(cutNav.hidden && !cutFrames.childElementCount && el('cut-shift').hidden &&
    cutLeft.disabled && cutRight.disabled, 'reversed marks remove stale samples and movement');
  seek(241);
  markEnd.click();
  check(cutExport.disabled === !window.CompressionStream, 'one millisecond of the next frame');
  try {
    window.CompressionStream = undefined;
    updateAnimationButton();
    check(!cutPreview.disabled && !cutBoard.disabled && cutExport.disabled, 'stills and preview independent of compression');
    cutPreview.click();
    check(playing && document.activeElement === stage && elapsed === 120 &&
      scrub.value === '0' && scrub.max === '121' && !el('preview').hidden, 'start preview');
    fitInside(el('exit-preview'), el('preview'));
    press(stage, 'ArrowRight');
    check(!playing && elapsed === 240 && scrub.value === '120', 'step to final millisecond');
    press(stage, 'End');
    check(!playing && elapsed === 240 && scrub.value === '121' && play.textContent === '重播', 'preview end');
    press(stage, ' ');
    check(playing && elapsed === 120 && !preview.ended, 'replay selected range');
    press(stage, 'Escape');
    check(!preview && !playing && elapsed === 241 && scrub.max === '6000' &&
      el('preview').hidden && cutEnd.value === '0.241', 'restore source timestamp');
  } finally {
    window.CompressionStream = compressor;
    updateAnimationButton();
  }
  cutClear.click();
  check(!cutStart.value && !cutEnd.value && cutExport.disabled && elapsed === 241, 'clear without seeking');
  markEnd.click();
  check(!cutStart.value && cutEnd.value === '0.241', 'open start');
  cutPreview.click();
  seek(51);
  markStart.click();
  check(!preview && !playing && elapsed === 51 && cutStart.value === '0.051', 'remark at source position');
  cutPreview.click();
  seek(20);
  cutUndo.click();
  check(!preview && !playing && elapsed === 71 && !cutStart.value && cutEnd.value === '0.241',
    'undo in preview keeps displayed source frame');
  cutRedo.click();
  check(!preview && !playing && elapsed === 71 && cutStart.value === '0.051', 'redo without preview');
  cutPreview.click();
  seek(20);
  cutClear.click();
  check(!preview && !playing && elapsed === 71 && scrub.value === '71' && cutPreview.disabled,
    'clear without restoring bookmark');
  seek(241);
  markEnd.click();
  navToggle.click();
  const sleeping = cutFrames.querySelector('canvas');
  for (let ms = 101; ms <= 152; ms++) {
    seek(ms);
    markStart.click();
  }
  markStart.click();
  for (let i = 0; i < 50; i++) cutUndo.click();
  check(cutUndo.disabled && !cutRedo.disabled && cutStart.value === '0.102', 'bounded history and duplicate marks');
  check(sleeping && cutFrames.hidden && cutFrames.querySelector('canvas') === sleeping, 'collapsed strip stays idle');
  navToggle.click();
  check(!cutFrames.hidden && cutFrames.firstElementChild.value === '102', 'redraw after collapsed edits');
  markStart.click();
  check(cutRedo.disabled && !cutUndo.disabled, 'edit after undo discards redo');
  for (let ms = 153; ms <= 160; ms++) {
    seek(ms);
    markStart.click();
    favoriteSave.click();
  }
  check(favorites.length === 8 && favoriteSave.disabled && favoriteName.disabled &&
    favorites.at(-1).fromMs === 159 && currentProject().format === 'eva-project/v2', 'bounded favorite list');
  const sheet = favoriteStoryboardPlan();
  check(!favoriteBoard.disabled && sheet.samples.length === 8 &&
    sheet.samples.every(({at, from, until}, i) => at === (i ? sheet.parts[i-1].end : 0) &&
      from === favorites[i].fromMs && until === favorites[i].untilMs), 'all eight saved ranges in playback order');
  const fullList = favorites, beforeUpdate = favoriteIndex, unchangedCut = cutIndex;
  favoriteUpdate.click();
  check(favoriteReview.open && favoriteTarget.length === 9 && !favoriteTarget.value &&
    favoriteApply.disabled && document.activeElement === favoriteTarget, 'explicit update target at capacity');
  favoriteTarget.selectedIndex = 4;
  favoriteTarget.onchange();
  for (const control of [favoriteTarget, favoriteApply, el('favorite-cancel'),
    ...favoriteReview.querySelectorAll('canvas,small')]) fitInside(control, favoriteReview);
  check(!favoriteApply.disabled && el('favorite-old').textContent.includes('0.155') &&
    el('favorite-new').textContent.includes('0.160') &&
    el('favorite-new').firstElementChild.toDataURL() === cutFrames.firstElementChild.firstElementChild.toDataURL(),
    'review old and new times with the selected first frame');
  el('favorite-cancel').click();
  check(!favoriteReview.open && !favoriteTarget.length && favorites === fullList &&
    favoriteIndex === beforeUpdate, 'cancel keeps favorites and history');
  favoriteUpdate.click();
  check(favoriteApply.disabled, 'target is never reused');
  favoriteTarget.selectedIndex = 4;
  favoriteTarget.onchange();
  favoriteApply.click();
  check(!favoriteReview.open && favoriteUpdate.disabled && favoriteIndex === beforeUpdate + 1 &&
    favorites.length === 8 && favorites[3].name === fullList[3].name &&
    favorites.every((item, i) => i === 3 ? item.fromMs === 160 && item.untilMs === 241 : item === fullList[i]) &&
    favoriteStoryboardPlan().samples[3].from === 160 && currentProject().favorites[3].fromMs === 160 &&
    document.activeElement === favoriteList.children[3].firstElementChild && cutIndex === unchangedCut &&
    elapsed === 160, 'update one range in place without modifying the marks or playhead');
  const updatedList = favorites;
  check(!press(document.activeElement, 'z', {ctrlKey:true}) && favorites === fullList && !favoriteUpdate.disabled,
    'undo update in one step');
  favoriteRedo.click();
  check(favorites === updatedList && favoriteUpdate.disabled, 'redo update');
  favoriteUndo.click();
  favoritePick.click();
  check(favoritePlay.disabled && favoriteBoard.disabled && favoriteExport.disabled && favoriteProject.disabled &&
    favoriteManage.disabled && favoriteUndo.disabled && favoriteRedo.disabled &&
    favoriteUpdate.disabled && favoriteSave.disabled, 'empty subset never plays or exports everything');
  favoriteAll.click();
  check(favoriteAll.disabled && favoriteSequence().length === 8, 'select every favorite');
  favoriteNone.click();
  const pickedRows = [...favoriteList.children].map(row => row.firstElementChild);
  pickedRows[5].click();
  pickedRows[1].click();
  for (const control of [favoritePick, favoriteAll, favoriteNone, favoritePlay, favoriteExport,
    favoriteBoard, favoriteProject, ...pickedRows, ...favoriteList.querySelectorAll('canvas')]) fitInside(control, el('cut'));
  check(!favoriteProject.disabled && favoriteProject.scrollWidth <= favoriteProject.clientWidth + 1,
    'selected project available and legible');
  const pickedSheet = favoriteStoryboardPlan();
  check(pickedSheet.samples.length === 2 && pickedSheet.samples[0].from === fullList[1].fromMs &&
    pickedSheet.samples[1].from === fullList[5].fromMs && pickedSheet.samples[1].at === 241 - fullList[1].fromMs &&
    el('favorite-duration').textContent.includes('2 / 8'), 'picked subset follows list order, not click order');
  favoritePlay.click();
  check(favoritePart.length === 2 && previewLength() === pickedSheet.until && favoritePick.disabled &&
    loop.title === '循环播放所选收藏' && loop.getAttribute('aria-label') === loop.title &&
    pickedRows[0].parentElement.hidden && pickedRows[1].hasAttribute('aria-current'), 'only picked ranges in preview');
  pickedRows[5].click();
  check(preview.index === 1 && pickedRows[5].hasAttribute('aria-current') &&
    +scrub.value === pickedSheet.samples[1].at, 'nonadjacent favorite maps to second playback position');
  el('exit-preview').click();
  check(pickedRows[1].getAttribute('aria-pressed') === 'true' &&
    pickedRows[0].getAttribute('aria-pressed') === 'false', 'preserve picks after preview');
  favoritePick.click();
  check(favoriteProject.hidden && favoriteProject.disabled &&
    favorites === fullList && favoriteIndex === beforeUpdate && !favoriteRedo.disabled &&
    cutIndex === unchangedCut && favoriteSequence().length === 8, 'exit picking without touching edit history');
  favoriteList.lastElementChild.lastElementChild.click();
  check(favorites.length === 7 && !favoriteName.disabled && !favoriteSave.disabled &&
    cutStart.value === '0.160' && document.activeElement === favoriteList.lastElementChild.firstElementChild,
    'removal leaves marks alone and preserves keyboard access');
  check(!press(document.activeElement, 'z', {ctrlKey:true}) && favorites.length === 8 &&
    favorites.at(-1).fromMs === 159 && !favoriteRedo.disabled, 'undo removal in list');
  check(!press(document.activeElement, 'z', {metaKey:true, shiftKey:true}) && favorites.length === 7 &&
    press(favoriteName, 'z', {ctrlKey:true}), 'redo removal without capturing native text shortcuts');
  favoriteName.value = 'draft';
  favoriteUpdate.click();
  favoriteTarget.selectedIndex = 1;
  favoriteTarget.onchange();
  // Begin in the middle of the picker. A single program visits every
  // performance exactly once without letting a late timer drift the clock.
  const choose = name => el('choices').querySelector('[value="' + name + '"]').click();
  choose('moon_boat');
  check(!cutEnd.value && cutExport.disabled && cutUndo.disabled && cutRedo.disabled, 'new clip clears selection');
  check(!favorites.length && !favoriteList.childElementCount && !favoriteName.value && favoriteBody.hidden &&
    !favoriteReview.open && !favoriteTarget.length && favoriteApply.disabled &&
    favoriteUndo.disabled && favoriteRedo.disabled && favoriteHistory.length === 1 &&
    currentProject().format === 'eva-project/v1', 'new clip clears favorites and unsaved labels');
  all.click();
  check(playing && program.length === 12 && new Set(program.map(t => t.id)).size === 12 &&
    !el('program').hidden && el('earlier').disabled && !el('later').disabled, 'start program');
  check(duration === 6400 && program[0].id === key, 'program origin');
  const total = program.at(-1).end;
  check(!programExport.hidden && programExport.disabled === !window.CompressionStream &&
    Number(programScrub.max) === total && Number(programScrub.value) === 0, 'program controls');
  fitInside(programScrub, el('program'));
  fitInside(el('program-time'), el('program'));
  fitInside(programExport, el('actions'));
  check(programScrub.clientWidth >= 90, 'program scrubber too small');
  const seekAll = ms => { programScrub.value = ms; programScrub.oninput(); };
  const jump = index => { part.selectedIndex = index; part.onchange(); };
  fitInside(part, el('program'));
  check(part.length === 12 && part.value === key && !cutScene.hidden, 'program chapters');
  jump(7);
  check(playing && key === program[7].id && elapsed === 0, 'jump while playing');
  seek(123);
  cutScene.click();
  check(!playing && elapsed === 123 && cutStart.valueAsNumber * 1000 === program[7].start &&
    cutEnd.valueAsNumber * 1000 === program[7].end, 'select current scene');
  fitInside(cutScene, el('cut'));
  jump(2);
  cutUndo.click();
  check(cutClear.disabled && cutUndo.disabled && key === program[2].id, 'undo entire scene after skip');
  cutRedo.click();
  check(cutStart.valueAsNumber * 1000 === program[7].start && cutEnd.valueAsNumber * 1000 === program[7].end &&
    key === program[2].id && elapsed === 0, 'restore both marks without moving playhead');
  cutClear.click();
  seekAll(4357);
  markStart.click();
  seekAll(8071);
  markEnd.click();
  check(cutStart.value === '4.357' && cutEnd.value === '8.071' &&
    cutExport.disabled === !window.CompressionStream && !playing, 'cross-scene cut');
  favoriteToggle.click();
  favoriteSave.click();
  check(cutBand.querySelectorAll('b').length === program.length - 1, 'scene boundaries on slider');
  press(cutBand, 'End');
  check(cutRight.disabled && cutBounds().from === total - 3714 && cutBounds().until === total &&
    cutFrames.lastElementChild.value === String(total - 1), 'move to program end');
  press(cutBand, 'Home');
  check(cutLeft.disabled && cutStart.value === '0.000' && cutEnd.value === '3.714' &&
    cutFrames.firstElementChild.value === '0', 'move to program start');
  cutUndo.click();
  cutUndo.click();
  check(cutStart.value === '4.357' && cutEnd.value === '8.071' &&
    +programScrub.value === 8071 && !playing, 'undo across scenes without seeking');
  const crop = animationPlan(programClips(), 1, false, 4357, 8071);
  check(crop[0].delay === 123 && crop.at(-1).delay === 21 &&
    crop.reduce((ms, frame) => ms + frame.delay, 0) === 3714, 'partial first and last frames');
  const samples = storyboardPlan(4357, 8071).samples;
  check(samples.map(s => s.at).join() === '4357,5100,5842,6585,7327,8070' &&
    samples.map(s => s.part).join() === '0,0,0,1,1,1', 'even cross-scene samples');
  const cards = [...cutFrames.children], images = cards.map(card => card.querySelector('canvas'));
  fitInside(navToggle, cutNav);
  check(cards.length === samples.length, 'one button per sample');
  for (const [i, card] of cards.entries()) {
    fitInside(card, cutFrames);
    fitInside(images[i], card);
    const {at, label} = samples[i];
    check(+card.value === at && card.getAttribute('aria-label').includes(label) &&
      card.textContent.includes((at/1000).toFixed(3)) && card.scrollWidth === card.clientWidth,
      'sample label, timestamp or width');
  }
  cards[0].click();
  check(!playing && key === 'moon_boat' && elapsed === 4357 && programScrub.value === '4357' &&
    cards[0].getAttribute('aria-current') === 'time', 'jump to a different clip');
  check(favorites.length === 1 && favoriteList.querySelector('[aria-current=true]') &&
    favorites[0].fromMs === 4357 && favorites[0].untilMs === 8071, 'favorites follow the full program');
  seekAll(8071);
  check(!cutFrames.querySelector('[aria-current]') && cards.every((card, i) =>
    card.isConnected && card.querySelector('canvas') === images[i]), 'seek keeps navigation and clears marker');
  for (let n = 1; n <= 6; n++) {
    const short = storyboardPlan(6399, 6399+n).samples;
    check(short.length === n && short.every((s,i) => s.at === 6399+i &&
      s.label === (i ? '初雪' : '月下泛舟')), 'millisecond cut across chapter boundary');
  }
  const originalBlob = HTMLCanvasElement.prototype.toBlob;
  try {
    let complete;
    HTMLCanvasElement.prototype.toBlob = done => { complete = done; };
    cutBoard.click();
    const first = complete;
    cutBoard.click();
    favoriteBoard.click();
    check(complete && first === complete && cutBoard.hasAttribute('aria-disabled') &&
      projects.disabled && cutExport.disabled && favoriteBoard.disabled, 'one storyboard at a time');
    complete(null);
    check(!cutBoard.disabled && !cutBoard.hasAttribute('aria-disabled') && !projects.disabled &&
      el('cut-message').textContent.includes('失败') && elapsed === 1671 && !playing, 'recover from PNG failure');
    favoriteBoard.click();
    const second = complete;
    favoriteBoard.click();
    cutBoard.click();
    check(second !== first && second === complete && favoriteBoard.hasAttribute('aria-disabled') &&
      cutBoard.disabled && favoriteExport.disabled && projects.disabled, 'single collection sheet export');
    complete(null);
    check(!favoriteBoard.hasAttribute('aria-disabled') && !cutBoard.disabled && !projects.disabled &&
      favoriteStatus.textContent.includes('失败'), 'recover from favorite sheet failure');
    favoriteBoard.click();
    favoriteList.lastElementChild.lastElementChild.click();
    complete(null);
    check(favoriteBoard.disabled && !favoriteStatus.textContent.includes('失败'), 'ignore stale sheet status');
    favoriteUndo.click();
  } finally {
    HTMLCanvasElement.prototype.toBlob = originalBlob;
  }
  // Use exact wall times so the browser test can cross multiple loops
  // and interrupt a pending timer without relying on scheduler latency.
  let now = performance.now();
  performance.now = () => now;
  const advance = ms => { now += ms; clearTimeout(timer); tick(); };
  try {
    seekAll(program[6].start + 123);
    // One interval overlaps the first and crosses a clip boundary by
    // one millisecond. The last entry jumps back to the opening scene.
    editCut('6.399', '6.401');
    favoriteSave.click();
    editCut('0.201', '0.304');
    favoriteSave.click();
    cutUndo.click();
    cutUndo.click();
    const beforeFavorites = JSON.stringify([currentProject(), cutIndex, cutHistory]);
    check(!favoritePlay.disabled && favoriteExport.disabled === !window.CompressionStream &&
      favoritePlan(1).reduce((sum, f) => sum + f.delay, 0) === 3819, 'collection timing');
    favoritePlay.click();
    for (const control of [favoritePart, el('favorite-prev'), el('favorite-next'), el('exit-preview')]) {
      fitInside(control, el('preview'));
    }
    for (const control of [favoritePlay, favoriteBoard, favoriteExport, el('favorite-duration')]) {
      fitInside(control, el('cut'));
      check(control.scrollWidth <= control.clientWidth, 'collection actions fit');
    }
    check(playing && preview.index === 0 && +scrub.max === 3819 && elapsed === 4357 &&
      favoriteUndo.disabled && favoriteRedo.disabled && el('favorite-tools').hidden && favoriteUpdate.hidden &&
      favoritePart.length === 3 && favoriteName.disabled && favoriteSave.disabled &&
      favoriteList.lastElementChild.lastElementChild.disabled, 'start collection at first saved mark');
    advance(3714);
    check(playing && preview.index === 1 && +scrub.value === 3714 && +programScrub.value === 6399,
      'overlap plays twice');
    advance(1);
    check(key === 'snow_day' && elapsed === 0 && preview.index === 1, 'inside short favorite');
    advance(1);
    check(key === 'moon_boat' && elapsed === 201 && favoritePart.selectedIndex === 2 &&
      el('favorite-next').disabled, 'ordered jump backwards');
    advance(103);
    check(!playing && preview.ended && +scrub.value === 3819 && elapsed === 303, 'exclusive collection end');
    play.click();
    check(playing && elapsed === 4357 && !preview.ended && preview.index === 0, 'replay collection');
    press(stage, 'PageDown');
    check(playing && elapsed === 6399 && preview.index === 1, 'skip while playing');
    press(stage, ' ');
    press(stage, 'PageUp');
    check(!playing && elapsed === 4357 && preview.index === 0, 'skip while paused');
    seek(3713);
    press(stage, 'ArrowRight');
    check(+scrub.value === 3714 && elapsed === 6399, 'step across collection seam');
    press(stage, 'End');
    press(stage, 'ArrowLeft');
    check(preview.index === 2 && +scrub.value < 3819 && !playing, 'step back from collection end');
    loop.click();
    press(stage, 'Home');
    play.click();
    advance(3819 * 4 + 3715);
    check(playing && preview.index === 1 && elapsed === 0 && key === 'snow_day', 'delayed full collection loop');
    loop.click();
    el('exit-preview').click();
    check(!preview && !playing && el('favorite-nav').hidden &&
      JSON.stringify([currentProject(), cutIndex, cutHistory]) === beforeFavorites, 'restore project and history');
    speed.value = '1.5';
    speed.onchange();
    cutPreview.click();
    check(playing && key === 'moon_boat' && elapsed === 4357 && scrub.max === '3714' &&
      programScrub.value === '4357' && loop.title.includes('选段'), 'preview across program');
    projects.click();
    press(project, 'Escape');
    check(!playing && preview && currentProject().positionMs === 4357, 'modal preserves preview');
    el('cancel-project').click();
    check(playing && preview && elapsed === 4357, 'resume preview after project dialog');
    view.click();
    checkView();
    fitInside(part, player);
    check(playing && [...part.options].every((option,i) => option.disabled === (i > 1)),
      'preview chapter limits');
    jump(1);
    check(playing && elapsed === 0 && key === 'snow_day', 'preview chapter jump');
    jump(0);
    check(playing && elapsed === 4357 && key === 'moon_boat', 'partial chapter start');
    press(stage, 'Escape');
    check(!viewing() && playing && preview && elapsed === 4357, 'escape view keeps preview');
    advance(1362);
    check(playing && key === 'snow_day' && elapsed === 0 && scrub.value === '2043' &&
      el('later').disabled && !el('earlier').disabled, 'preview boundary at 1.5x');
    press(stage, ' ');
    press(stage, 'PageDown');
    check(!playing && elapsed === 0 && key === 'snow_day', 'cannot skip beyond preview');
    press(stage, 'ArrowLeft');
    check(!playing && key === 'moon_boat' && elapsed < duration && elapsed > 4357, 'previous scene frame');
    press(stage, 'Home');
    check(elapsed === 4357 && !playing, 'preview home');
    loop.click();
    press(stage, ' ');
    now += (3 * 3714 + 2043) / 1.5;
    speed.value = '2';
    speed.onchange();
    check(playing && rate === 2 && key === 'snow_day' && elapsed === 0, 'late preview speed change');
    advance(836);
    check(key === 'moon_boat' && elapsed === 4358 && playing, 'one millisecond of preview overshoot');
    loop.click();
    advance(2000);
    check(!playing && key === 'snow_day' && elapsed === 1670 && scrub.value === '3714' &&
      play.textContent === '重播', 'stop on last included frame');
    cutPreview.click();
    seek(2044);
    check(!playing && key === 'snow_day' && elapsed === 1, 'scrub relative to cut');
    el('compare').click();
    press(lineup, 'Home');
    check(preview && key === 'moon_boat' && comparison.max === '3714' && elapsed === 4357,
      'comparison shares preview clock');
    press(lineup, 'Escape');
    check(!!preview, 'modal escape preserves preview');
    el('dismiss').click();
    el('exit-preview').click();
    check(!playing && !preview && key === program[6].id && elapsed === 123 && !el('later').disabled &&
      loop.title.includes('整场'), 'restart preserves original bookmark');
    speed.value = '1';
    speed.onchange();
  } finally {
    delete performance.now;
  }
  check(el('cut').scrollWidth === el('cut').clientWidth, 'cut controls overflow');
  el('cut').open = false;
  seekAll(program[6].start);
  check(key === program[6].id && !playing && elapsed === 0 && scrub.value === '0', 'seek to cut');
  seek(317);
  check(Number(programScrub.value) === program[6].start + 317, 'local seek updates program');
  loop.click();
  seekAll(total);
  check(key === program.at(-1).id && !playing && elapsed === duration, 'seek last frame while looping');
  check(cutStart.value === '4.357' && cutEnd.value === '8.071', 'program seek preserves cut');
  loop.click();
  seekAll(5120);
  check(key === 'moon_boat' && !playing && elapsed === 5120, 'backward program seek');
  seekAll(6060);
  check(!playing && elapsed === 6060 && el('program-time').textContent === '0:06.0 / 1:00.5',
    'program clock while dragging');
  seekAll(0);
  advanceProgram(duration + 230);
  check(key === 'snow_day' && duration === 6000 && elapsed === 230 && playing &&
    Number(programScrub.value) === 6630, 'program time carry');
  seek(420);
  mode.value = 'Calm';
  mode.onchange();
  check(!playing && elapsed === 420 && track.mode === 'Calm' && program, 'paused motion change');
  mode.value = 'Full';
  mode.onchange();
  press(stage, 'PageUp');
  check(key === 'moon_boat' && elapsed === 0 && !playing, 'paused program back');
  el('later').click();
  check(key === 'snow_day' && elapsed === 0 && !playing, 'paused program forward');
  el('earlier').click();
  el('compare').click();
  const focused = portraits.children[2];
  focused.focus();
  press(focused, 'PageDown');
  check(document.activeElement === focused && key === 'snow_day', 'keyboard focus after skip');
  advanceProgram(program[5].start - program[1].start + 100);
  check(document.activeElement === focused, 'keyboard focus after automatic advance');
  check(tiles.length === 8 && tiles.every(t => t.clip.key === program[5].id) &&
    elapsed === 100 && playing, 'program comparison');
  el('dismiss').click();
  advanceProgram(total - program[5].start);
  check(key === program.at(-1).id && !playing && elapsed === duration &&
    el('later').disabled, 'program ends once');
  play.click();
  check(key === 'moon_boat' && elapsed === 0 && playing, 'program replay');
  loop.click();
  advanceProgram(total * 3 + program[1].start + 210);
  check(key === 'snow_day' && elapsed === 210 && playing, 'whole program loop');
  loop.click();
  all.click();
  check(!program && el('program').hidden && programExport.hidden && key === 'snow_day' && elapsed === 210 && playing,
    'leave program without restarting scene');
  // The draft is isolated from playback. Empty, one-scene and reordered
  // programs use exactly the same controls as the twelve-scene program.
  const edit = el('edit'), begin = el('begin');
  const pick = id => catalog.querySelector('[value=' + id + ']').click();
  const move = (index, action) => orderList.children[index].querySelector('[value=' + action + ']').click();
  fitInside(edit, el('program-head'));
  edit.click();
  check(editor.open && !playing && begin.disabled && !el('empty').hidden &&
    el('save-order').disabled && !el('open-order').disabled, 'empty playlist');
  for (const id of ['open-order','save-order','file-status']) fitInside(el(id), editor);
  el('select-all').click();
  check(el('select-all').disabled && !el('save-order').disabled &&
    el('summary').textContent.includes('1:00.5'), 'select all');
  check(editor.scrollWidth === editor.clientWidth && el('arrange').scrollWidth === el('arrange').clientWidth,
    'playlist overflow');
  fitInside(begin, editor);
  fitInside(el('summary'), editor);
  el('clear-order').click();
  pick('angry');
  pick('angry');
  check(begin.disabled && orderList.children.length === 0, 'deselect last scene');
  pick('happy');
  begin.click();
  check(!editor.open && playing && program.length === 1 && key === 'happy' &&
    el('earlier').disabled && el('later').disabled, 'solo program');
  advanceProgram(duration);
  check(!playing && elapsed === duration, 'solo end');
  play.click();
  edit.click();
  check(!playing && draft.join() === 'happy', 'resume editing');
  pick('moon_boat');
  pick('quiet');
  pick('curious');
  move(1,'up');
  check(document.activeElement.parentElement === orderList.firstElementChild, 'focus after moving up');
  move(1,'down');
  move(2,'remove');
  check(draft.join() === 'moon_boat,quiet,curious' &&
    el('summary').textContent.includes('0:15.7'), 'reorder and remove');
  begin.click();
  check(playing && key === 'moon_boat' && program.length === 3 && programScrub.max === '15700', 'custom start');
  check([...part.options].map(option => option.value).join() === 'moon_boat,quiet,curious',
    'custom chapters');
  seekAll(6400);
  check(!playing && key === 'quiet' && elapsed === 0, 'custom boundary');
  markStart.click();
  seekAll(program[2].start);
  markEnd.click();
  cutPreview.click();
  check(part.options[0].disabled && !part.options[1].disabled && part.options[2].disabled,
    'exact chapter bounds');
  press(stage, 'End');
  check(!playing && key === 'quiet' && elapsed === duration-1 && el('earlier').disabled &&
    el('later').disabled, 'custom single-scene range ends exactly at next scene');
  seekAll(program[2].start);
  check(!preview && key === 'curious' && elapsed === 0 && !cutClear.disabled, 'full seek leaves preview');
  cutClear.click();
  seekAll(6400);
  edit.click();
  el('clear-order').click();
  el('cancel-order').click();
  check(!editor.open && !playing && key === 'quiet' && program.length === 3 && elapsed === 0,
    'cancel while paused');
  press(stage, 'PageDown');
  check(!playing && key === 'curious', 'custom skip');
  choose('moon_boat');
  check(playing && program.length === 3, 'jump inside custom program');
  loop.click();
  advanceProgram(15700 + 6500);
  check(key === 'quiet' && elapsed === 100 && playing, 'custom loop');
  loop.click();
  edit.click();
  check(draft.join() === 'moon_boat,quiet,curious', 'discard cancelled draft');
  el('cancel-order').click();
  check(playing && key === 'quiet', 'cancel restores playback');
  choose('snow_day');
  check(!program && programExport.hidden && playing, 'jump outside custom program');
  all.click();
  start = performance.now() - duration - 45;
  speed.value = '2';
  speed.onchange();
  check(key === program[1].id && rate === 2 && playing && elapsed >= 45, 'late speed change');
  start = performance.now() - duration / rate - 50;
  skin.selectedIndex = 2;
  skin.onchange();
  check(key === program[2].id && track.skin === skins[2] && playing && elapsed >= 100, 'late skin change');
  speed.value = '1';
  speed.onchange();
  skin.selectedIndex = 0;
  el('motion').click();
  check(!program && el('program').hidden, 'tab switch clears program');
  el('show').click();
  seek(120);
  const png = snapshot();
  check(png.width > 0 && png.height > 0 && png.toDataURL().startsWith('data:image/png;'), 'PNG');
  const pixels = png.getContext('2d').getImageData(0,0,png.width,png.height).data;
  check(new Set(new Uint32Array(pixels.buffer)).size > 1 && elapsed === 120, 'empty or restarted export');
  check(scrub.clientWidth >= 90, 'scrubber too small');
  check(document.body.scrollWidth <= innerWidth, 'player overflow');
  el('compare').click();
  press(lineup, 'ArrowRight');
  check(elapsed === 240 && Number(comparison.value) === 240, 'compare keyboard');
  // Even a failed encoder must leave the dialog and its keyboard controls usable.
  const encoder = HTMLCanvasElement.prototype.toBlob;
  try {
    HTMLCanvasElement.prototype.toBlob = callback => callback(null);
    comparePNG.click();
    check(!comparePNG.hasAttribute('aria-disabled') && compareStatus.textContent.includes('失败') &&
      elapsed === 240 && !playing && lineup.open, 'comparison export failure');
    fitInside(compareStatus, lineup);
    fitInside(comparePNG, lineup);
  } finally {
    HTMLCanvasElement.prototype.toBlob = encoder;
  }
  comparison.value = 960;
  comparison.oninput();
  const fox = tiles[1].drawing.textContent;
  portraits.children[1].click();
  check(!lineup.open && !playing && elapsed === 960 && skin.value === skins[1] &&
    art.textContent === fox, 'apply paused skin');
  const before = art.textContent;
  const initialContrast = high;
  contrast.click();
  check(high !== initialContrast && art.textContent === before, 'contrast');
  contrast.click();
  el('compare').click();
  el('compare-play').click();
  check(playing && el('compare-play').textContent === play.textContent, 'shared play');
  all.click();
  check(program && playing, 'program before motion freeze');
  cutEnd.value = '1';
  cutEnd.oninput();
  favoriteSave.click();
  check(favorites.length === 1, 'store before freeze');
  cutPreview.click();
  check(preview && playing, 'preview before motion freeze');
  const change = new Event('change');
  Object.defineProperty(change, 'matches', {value: true});
  reduced.dispatchEvent(change);
  check(mode.value === 'Static' && !playing && !program && !preview && cutPreview.disabled && el('preview').hidden &&
    !favorites.length && el('cut-favorites').hidden &&
    all.disabled && animation.disabled && programExport.hidden && play.disabled && speed.disabled && loop.disabled &&
    el('next').disabled && el('prev').disabled && comparison.disabled &&
    el('compare-play').disabled && compareAnimation.disabled && !comparePNG.disabled &&
    art.textContent === tiles[1].drawing.textContent, 'motion freeze');
  check(!el('help').textContent.includes('空格') && !stage.getAttribute('aria-label').includes('方向键'),
    'stale motion freeze hints');
  el('dismiss').click();
  view.click();
  checkView();
  press(stage, ' ');
  press(stage, 'O');
  check(!playing && !cutEnd.value && !program && cutScene.hidden && cutBoard.disabled && cutUndo.disabled && cutRedo.disabled,
    'still view respects reduced motion');
  press(stage, 'Escape');
  check(!viewing() && !playing, 'leave still view');
  parent.document.title = 'PASS ' + count;
} catch (error) {
  parent.document.title = 'FAIL ' + error.message;
}
