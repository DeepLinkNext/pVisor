import { CHAPTERS, DURATION, EVENTS, INITIAL_FILES, INITIAL_TIME, SESSIONS, counters, label, stateAt } from './home-scenario.js';
import { escapeHTML as esc, historySVG, WINDOW } from './home-history.js';

function mountDemo(root) {
  const locale = root.dataset.locale;
  const tr = (zh, en) => locale === 'zh' ? zh : en;
  const $ = selector => root.querySelector(selector);
  const motion = matchMedia('(prefers-reduced-motion: reduce)');
  const filePicker = $('[data-file]');
  const conflictNote = tr('原文件已变，拒绝覆盖。你的金额说明仍在项目中。', 'The file changed. Your currency note was kept and the overwrite was blocked.');
  let time = INITIAL_TIME, state = stateAt(time), selected = null, chosenFile = null;
  let playing = false, speed = 1, frame = 0, previous = 0, drawn = -1, signature = '';
  let wantsPlayback = !motion.matches, inView = false;
  let following = true, historyLeft = 0, fit = false, drag = null;
  const clock = t => `${Math.floor(t / 60)}:${String(Math.floor(t % 60)).padStart(2, '0')}`;
  const status = j => ({ running: tr('执行中', 'running'), review: tr('待审查', 'review'), failed: tr('测试失败', 'test failed'), conflict: tr('接收冲突', 'conflict'), applied: tr('已接收', 'applied'), dropped: tr('已清理', 'cleared') })[j.status];
  const bot = (color, n) => {
    const rows = ['0010100', '0111110', n % 2 ? '1101011' : '1011101', '1111111', '0111110', '0100010'];
    return `<svg class="pv-agent-icon" viewBox="0 0 28 24" aria-hidden="true">${rows.flatMap((row, y) => [...row].map((v, x) => v === '1' ? `<rect x="${x * 4}" y="${y * 4}" width="4" height="4" fill="${color}"/>` : '')).join('')}</svg>`;
  };
  function preserveFocus(container, html) {
    const active = document.activeElement;
    const pick = container.contains(active) ? active?.dataset.pick : null;
    container.innerHTML = html;
    if (pick) container.querySelector(`[data-pick="${pick}"][aria-pressed]`)?.focus({ preventScroll: true });
  }
  function renderHistory() {
    if (following) historyLeft = Math.max(0, time - WINDOW + 8);
    const graph = $('[data-history-canvas]');
    preserveFocus(graph, historySVG(state, { width: graph.clientWidth, left: historyLeft, fit, selected, locale }));
    const range = $('[data-history-range]');
    range.max = Math.max(0, time - WINDOW + 8); range.value = historyLeft;
    range.disabled = fit || Number(range.max) === 0;
    $('[data-action="fit"]').setAttribute('aria-pressed', String(fit));
    $('[data-action="follow"]').disabled = following && !fit;
  }
  function renderSessions() {
    const cards = SESSIONS.map((info, n) => {
      const j = state.sessions[info.id];
      if (!j) return `<div class="pv-session-placeholder">${bot(info.color, n)}<span>${info.code} · ${esc(label(info.title, locale))}</span><small>${tr('等待前序任务', 'waiting')}</small></div>`;
      const pending = Object.keys(j.upper).length;
      const progress = j.end === null ? Math.min(90, 12 + (time - j.start) * 2) : 100;
      return `<button type="button" class="pv-sim-session" data-pick="${j.id}" data-state="${j.status}" aria-pressed="${selected === j.id}" style="--session-color:${j.color}">
        <span class="pv-session-top">${bot(j.color, n)}<strong>${j.code}</strong><span>${esc(j.agent)}</span></span>
        <span class="pv-session-name">${esc(label(j.title, locale))}</span>
        <span class="pv-session-status">${esc(status(j))}${j.tests ? ` · ${j.tests.passed}/${j.tests.total}` : ''}</span>
        <span class="pv-session-bottom">${pending} ${tr('暂存', 'staged')} · ${j.applied.length} ${tr('接收', 'kept')}</span>
        <span class="pv-session-progress"><i style="width:${progress}%"></i></span>
      </button>`;
    });
    const session = state.sessions[selected];
    if (session) {
      // The two-column board keeps its selected row intact above the inline inspector.
      const rowEnd = 2 * Math.ceil((SESSIONS.findIndex(j => j.id === selected) + 1) / 2);
      const message = session.conflicts.length ? conflictNote : label(session.task, locale);
      cards.splice(rowEnd, 0, `<div class="pv-selection">
        <strong>${session.code}</strong> ${esc(message)}
        <a href="#task-inspector">${tr('查看差异与记录', 'Inspect diff and activity')}</a>
      </div>`);
    }
    preserveFocus($('[data-sessions]'), cards.join(''));
  }
  function logHTML(entries) {
    return `<div class="pv-activity-log">${entries.map(e => `<div class="pv-log-entry" data-kind="${e.type}"><span class="pv-log-time">${clock(e.t)} ${e.session ? state.sessions[e.session].code : tr('你', 'you')}</span><span>${esc(label(e.message, locale))}</span></div>`).join('')}</div>`;
  }
  function renderInspector() {
    const session = state.sessions[selected];
    $('[data-inspector-title]').textContent = session ? label(session.title, locale) : tr('协调记录', 'Coordination');
    $('[data-inspector-code]').textContent = session ? `${session.code} · ${session.agent}` : 'checkout';
    if (!session) {
      const significant = state.log.filter(e => !['read', 'write'].includes(e.type));
      $('[data-summary]').textContent = tr('选择任务，查看它的差异和执行记录。', 'Select a task to inspect its diff and activity.');
      filePicker.parentElement.hidden = true;
      $('[data-diff]').replaceChildren();
      $('[data-activity]').innerHTML = logHTML(significant.slice(-7));
      return;
    }
    $('[data-summary]').textContent = label(session.task, locale);
    // Keep accepted files available for inspection, with their original proposal.
    const writes = session.log.filter(e => e.type === 'write');
    const files = [...new Set([...Object.keys(session.upper), ...writes.map(e => e.path), ...session.applied])];
    if (!files.includes(chosenFile)) chosenFile = files[0] || null;
    filePicker.parentElement.hidden = !files.length;
    if (files.length !== filePicker.length || files.some((p, i) => p !== filePicker.options[i].value)) {
      filePicker.replaceChildren(...files.map(path => new Option(path, path)));
    }
    if (chosenFile) filePicker.value = chosenFile;
    const path = chosenFile;
    const proposed = path ? session.upper[path] ?? [...writes].reverse().find(e => e.path === path)?.content : null;
    const before = path ? session.baseline[path] : null;
    let diff = '';
    if (proposed !== null && proposed !== undefined) {
      const oldLines = (before || '').split('\n');
      const newLines = proposed.split('\n');
      diff = oldLines.filter(l => l && !newLines.includes(l)).map(l => `<span class="pv-diff-removed">− ${esc(l)}</span>`).join('');
      diff += newLines.map(l => `<span class="${oldLines.includes(l) ? 'pv-diff-context' : 'pv-diff-added'}">${oldLines.includes(l) ? '  ' : '+ '}${esc(l)}</span>`).join('');
    }
    const conflict = session.conflicts.includes(path);
    const disposition = session.applied.includes(path) ? tr('已接收', 'accepted') : session.status === 'dropped' ? tr('已丢弃 · 历史记录', 'discarded · history') : tr('候选差异', 'proposed diff');
    $('[data-diff]').innerHTML = `
      ${conflict ? `<p class="pv-conflict-note">${conflictNote}</p>` : ''}
      ${path ? `<div class="pv-diff-panel"><div class="pv-diff-label">${disposition}</div><pre><code>${diff}</code></pre></div>` : `<div class="pv-panel-empty">${tr('尚无候选修改', 'No proposed edits yet')}</div>`}
      ${session.tests ? `<p class="pv-test-badge" data-pass="${session.tests.passed === session.tests.total}">${session.tests.passed}/${session.tests.total} ${tr('示例测试', 'example tests')}</p>` : ''}`;
    $('[data-activity]').innerHTML = `<div class="pv-terminal-heading">${tr('任务记录', 'Task activity')} · Host</div>${logHTML(session.log.slice(-4))}`;
  }
  function renderProject() {
    const price = state.files['shop/pricing.py'];
    const note = price.includes('Amounts are in USD');
    const changed = Object.entries(state.files).filter(([p, c]) => INITIAL_FILES[p] !== c);
    $('[data-project]').innerHTML = `<div class="pv-project-heading"><strong>${tr('原项目', 'Your project')}</strong><span>${changed.length} ${tr('个文件变化', 'changed files')}</span></div>
      <div class="pv-project-check">${note ? '✓' : '·'} ${tr('用户的金额单位说明', 'Your currency note')}</div>
      <div class="pv-project-check">✓ ${tr('README 未提交草稿保留', 'Uncommitted README preserved')}</div>
      <div class="pv-project-check">${state.verification ? '✓ 20/20' : '◌'} ${state.verification ? tr('最终示例测试通过', 'final example tests pass') : tr('等待最终组合验证', 'final verification pending')}</div>`;
  }
  function render(force = false) {
    state = stateAt(time);
    const key = `${state.history.length}/${selected}`;
    if (force || key !== signature) {
      signature = key;
      const c = counters(state);
      $('[data-metrics]').innerHTML = [
        [c.running, tr('正在执行', 'running')], [c.staged, tr('候选文件', 'staged files')],
        [c.accepted, tr('已接收文件', 'accepted files')], [c.conflicts, tr('冲突拦截', 'conflict caught')],
      ].map(([n, name]) => `<div><strong>${n}</strong><span>${name}</span></div>`).join('');
      renderSessions(); renderProject(); renderInspector();
    }
    renderHistory();
    const chapter = CHAPTERS.findLastIndex(c => c.t <= time);
    $('[data-chapter-number]').textContent = String(chapter + 1).padStart(2, '0');
    $('[data-caption]').textContent = label(CHAPTERS[chapter].note, locale);
    root.querySelectorAll('[data-chapter]').forEach(b => b.setAttribute('aria-pressed', String(Number(b.dataset.chapter) === chapter)));
    $('[data-time-range]').value = Math.floor(time);
    $('[data-time-range]').setAttribute('aria-valuetext', clock(time));
    $('[data-clock]').textContent = `${clock(time)} / ${clock(DURATION)}`;
    $('[data-action="next"]').disabled = time >= DURATION;
    root.dataset.time = String(Math.floor(time));
    root.dataset.playing = String(playing);
  }
  function pause(manual = true) {
    if (manual) wantsPlayback = false;
    playing = false; cancelAnimationFrame(frame); previous = 0;
    $('[data-action="play"]').textContent = tr('播放', 'Play');
    root.dataset.playing = 'false';
  }
  function tick(now) {
    if (!playing) return;
    if (previous) time = Math.min(DURATION, time + (now - previous) / 1000 * speed);
    previous = now;
    if (time >= DURATION) { pause(); render(); return; }
    if (now - drawn > 120) { render(); drawn = now; }
    frame = requestAnimationFrame(tick);
  }
  function play() {
    wantsPlayback = true;
    if (playing) return;
    if (time >= DURATION) { time = 0; selected = null; }
    playing = true; previous = 0; following = true;
    $('[data-action="play"]').textContent = tr('暂停', 'Pause');
    root.dataset.playing = 'true';
    frame = requestAnimationFrame(tick);
  }
  function seek(next) {
    pause(); time = Math.max(0, Math.min(DURATION, next)); following = true;
    if (selected && !stateAt(time).sessions[selected]) selected = null;
    render(true);
    $('[data-announcement]').textContent = label(CHAPTERS.findLast(c => c.t <= time).note, locale);
  }
  function pick(id) {
    pause();
    selected = selected === id ? null : id;
    chosenFile = null;
    render(true);
    const session = state.sessions[selected];
    $('[data-announcement]').textContent = session
      ? `${session.code} · ${session.conflicts.length ? conflictNote : status(session)}`
      : tr('任务总览', 'Task overview');
  }
  function click(e) {
    const picked = e.target.closest('[data-pick]');
    if (picked && !drag?.moved) {
      pick(picked.dataset.pick);
      if (picked.matches('.pv-sim-session')) {
        $('.pv-selection')?.scrollIntoView({ block: 'nearest', behavior: 'instant' });
      }
      return;
    }
    const chapter = e.target.closest('[data-chapter]');
    if (chapter) { seek(CHAPTERS[Number(chapter.dataset.chapter)].t); return; }
    switch (e.target.closest('[data-action]')?.dataset.action) {
      case 'play': playing ? pause() : play(); break;
      case 'reset': selected = null; chosenFile = null; fit = false; seek(0); break;
      case 'next': seek(EVENTS.find(e => e.t > time)?.t ?? DURATION); break;
      case 'overview': pick(null); break;
      case 'fit': fit = !fit; renderHistory(); break;
      case 'follow': following = true; fit = false; renderHistory(); break;
    }
  }
  function input(e) {
    if (e.target.matches('[data-time-range]')) seek(Number(e.target.value));
    if (e.target.matches('[data-history-range]')) { following = false; historyLeft = Number(e.target.value); renderHistory(); }
  }
  function change(e) {
    if (e.target.matches('[data-speed]')) speed = Number(e.target.value);
    if (e.target === filePicker) { chosenFile = filePicker.value; renderInspector(); }
  }
  function inspect(e) {
    if (e.target === filePicker || e.target.matches('.pv-history-tag, .pv-sim-session')) pause();
  }
  function keydown(e) {
    if (e.target.matches('.pv-history-tag') && ['Enter', ' '].includes(e.key)) { e.preventDefault(); pick(e.target.dataset.pick); }
  }
  const graph = $('[data-history-canvas]');
  function pointerDown(e) {
    if (e.button !== 0 || e.target.closest('[data-pick]') || fit) return;
    drag = { x: e.clientX, left: historyLeft, moved: false };
    graph.setPointerCapture(e.pointerId);
  }
  function pointerMove(e) {
    if (!drag) return;
    const delta = e.clientX - drag.x;
    if (Math.abs(delta) > 4) drag.moved = true;
    if (drag.moved) {
      following = false;
      historyLeft = Math.max(0, Math.min(Math.max(0, time - WINDOW + 8), drag.left - delta / Math.max(1, graph.clientWidth - 100) * WINDOW));
      renderHistory();
    }
  }
  function pointerUp() { drag = null; }
  const visibility = () => {
    if (wantsPlayback && inView && !document.hidden && time < DURATION) play();
    else if (playing) pause(false);
  };
  const suspend = () => pause(false);
  const motionChange = () => { if (motion.matches) pause(); };
  const resize = new ResizeObserver(() => renderHistory());
  const intersection = new IntersectionObserver(entries => {
    inView = entries[0].isIntersecting;
    visibility();
  });
  root.addEventListener('click', click); root.addEventListener('input', input);
  root.addEventListener('change', change); root.addEventListener('keydown', keydown);
  root.addEventListener('focusin', inspect);
  filePicker.addEventListener('pointerdown', inspect);
  graph.addEventListener('pointerdown', pointerDown); graph.addEventListener('pointermove', pointerMove);
  graph.addEventListener('pointerup', pointerUp); graph.addEventListener('pointercancel', pointerUp);
  document.addEventListener('visibilitychange', visibility); window.addEventListener('pagehide', suspend);
  window.addEventListener('pageshow', visibility); motion.addEventListener('change', motionChange);
  $('[data-time-range]').max = DURATION;
  $('[data-chapters]').innerHTML = CHAPTERS.map((c, i) => `<button type="button" data-chapter="${i}" aria-pressed="false"><span>0${i + 1}</span>${esc(label(c.title, locale))}</button>`).join('');
  $('[data-fallback]').hidden = true; $('.pv-simulation').hidden = false; $('.pv-demo-controls').hidden = false;
  root.dataset.ready = 'true'; render(true); resize.observe(graph); intersection.observe(root);
  return () => {
    playing = false; cancelAnimationFrame(frame); resize.disconnect(); intersection.disconnect();
    root.removeEventListener('click', click); root.removeEventListener('input', input); root.removeEventListener('change', change); root.removeEventListener('keydown', keydown);
    root.removeEventListener('focusin', inspect);
    filePicker.removeEventListener('pointerdown', inspect);
    graph.removeEventListener('pointerdown', pointerDown); graph.removeEventListener('pointermove', pointerMove); graph.removeEventListener('pointerup', pointerUp); graph.removeEventListener('pointercancel', pointerUp);
    document.removeEventListener('visibilitychange', visibility); window.removeEventListener('pagehide', suspend);
    window.removeEventListener('pageshow', visibility); motion.removeEventListener('change', motionChange);
  };
}

function mountMechanisms() {
  const cards = [...document.querySelectorAll('.pv-idea-diagram')];
  const media = matchMedia('(prefers-reduced-motion: reduce)');
  const visible = new Set();
  const button = document.querySelector('[data-motion-toggle]');
  const zh = document.documentElement.lang.startsWith('zh');
  let paused = false;
  const update = () => {
    cards.forEach(card => card.classList.toggle('pv-animating', visible.has(card) && !document.hidden && !media.matches && !paused));
    if (button) {
      button.hidden = false; button.disabled = media.matches;
      button.setAttribute('aria-pressed', String(paused || media.matches));
      button.textContent = media.matches ? (zh ? '已减少动态' : 'Reduced motion') : paused ? (zh ? '播放动画' : 'Play motion') : (zh ? '暂停动画' : 'Pause motion');
    }
  };
  const toggle = () => { paused = !paused; update(); };
  button?.addEventListener('click', toggle);
  const observer = new IntersectionObserver(entries => { entries.forEach(e => e.isIntersecting ? visible.add(e.target) : visible.delete(e.target)); update(); });
  cards.forEach(card => observer.observe(card));
  media.addEventListener('change', update); document.addEventListener('visibilitychange', update);
  update();
  return () => { observer.disconnect(); button?.removeEventListener('click', toggle); media.removeEventListener('change', update); document.removeEventListener('visibilitychange', update); };
}
function mountFilm() {
  const link = document.querySelector('[data-film-link]');
  const dialog = document.querySelector('.pc-home-film');
  const video = dialog?.querySelector('video');
  if (!link || !dialog?.showModal || !video?.canPlayType('video/mp4')) return () => {};
  const error = dialog.querySelector('.pc-film-error');
  const retry = dialog.querySelector('[data-film-retry]');
  const failed = () => { error.hidden = false; };
  function play() {
    if (document.activeElement === retry) video.focus();
    if (video.error) video.load();
    error.hidden = true;
    video.play().catch(reason => {
      if (reason.name !== 'AbortError' && dialog.open) failed();
    });
  }
  function open(event) {
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    dialog.showModal();
    play();
  }
  const pause = () => video.pause();
  link.addEventListener('click', open);
  video.addEventListener('error', failed);
  retry.addEventListener('click', play);
  dialog.addEventListener('close', pause);
  return () => {
    pause();
    link.removeEventListener('click', open);
    video.removeEventListener('error', failed);
    retry.removeEventListener('click', play);
    dialog.removeEventListener('close', pause);
  };
}

let cleanup = () => {};
function initialize() {
  cleanup();
  const filmCleanup = mountFilm();
  const root = document.querySelector('[data-pv-demo]');
  const demoCleanup = root ? mountDemo(root) : () => {};
  const mechanismCleanup = mountMechanisms();
  cleanup = () => { filmCleanup(); demoCleanup(); mechanismCleanup(); };
}
if (globalThis.document$?.subscribe) globalThis.document$.subscribe(initialize);
else initialize();
