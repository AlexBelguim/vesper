(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const params = new URLSearchParams(window.location.search);
  const winId = params.get('winId') || '';

  const $ = (id) => document.getElementById(id);
  const appWin = window.__TAURI__.window.getCurrentWindow();

  function applyState(info) {
    if (!info) return;
    const inp = $('detUrl');
    if (document.activeElement !== inp) {
      const isInternal = (info.url || '').includes('tauri.localhost/newtab.html');
      inp.value = isInternal ? '' : info.url || '';
    }
  }

  $('detBar').addEventListener('mousedown', (e) => {
    if (e.button !== 0 || e.target !== $('detBar')) return;
    if (e.detail === 2) {
      appWin.toggleMaximize().catch(() => {});
    } else {
      appWin.startDragging().catch(() => {});
    }
  });

  $('detBack').onclick = () => invoke('detached_nav_action', { winId, action: 'back' }).catch(console.error);
  $('detForward').onclick = () => invoke('detached_nav_action', { winId, action: 'forward' }).catch(console.error);
  $('detReload').onclick = () => invoke('detached_nav_action', { winId, action: 'reload' }).catch(console.error);
  $('detDock').onclick = () => invoke('detached_dock_to_main', { winId }).catch(console.error);

  $('detMin').onclick = () => appWin.minimize();
  $('detMax').onclick = () => appWin.toggleMaximize();
  $('detClose').onclick = () => appWin.close();

  $('detForm').onsubmit = (e) => {
    e.preventDefault();
    const val = $('detUrl').value.trim();
    invoke('detached_navigate', { winId, url: val || 'home://newtab' }).catch(console.error);
  };

  listen('detached:state', (evt) => applyState(evt.payload));
  if (winId) {
    invoke('detached_get_state', { winId }).then(applyState).catch(() => {});
  }
})();
