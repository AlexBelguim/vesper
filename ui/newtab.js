(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  const $ = (id) => document.getElementById(id);
  let state = null;
  let config = null;
  let tpSnap = null;

  // The edition for everyone: a new tab is the chosen search engine itself.
  let leaving = false;
  function searchHome() {
    try {
      const u = new URL(String(config.searchEngine || '').replace('%s', ''));
      return /^https?:$/.test(u.protocol) ? u.origin + '/' : '';
    } catch (_) {
      return '';
    }
  }

  function render() {
    if (!config || !state) return;
    if (state.publicEdition && !leaving) {
      const home = searchHome();
      if (home) {
        leaving = true;
        location.replace(home);
        return;
      }
    }
    const homeOn = Boolean(state.homeConnected);
    const tpOn = Boolean(state.tabpaladinConnected);
    const isHttps = ((state && state.mode) || config.mode) === 'https';

    $('ntModeBtn').classList.toggle('hidden', !homeOn);
    $('ntModeBtn').textContent = isHttps ? 'HTTPS Mode' : 'LAN Mode';
    $('statRam').textContent = `☾ ${state.sleepingCount || 0} sleeping · ${state.awakeCount || 0} awake`;
    $('statShield').textContent = `🛡 ${(state.totalBlockedAds || 0) + (state.totalBlockedPopups || 0)} blocked`;

    $('ntHomeSection').classList.toggle('hidden', !homeOn);
    const grid = $('ntAppsGrid');
    grid.innerHTML = '';
    if (homeOn) {
      let lanHost = '';
      try { lanHost = new URL(config.homeLocalUrl).hostname || ''; } catch (_) {}

      for (const app of config.apps || []) {
        const localTarget = app.localUrl || (lanHost && app.port ? `http://${lanHost}:${app.port}` : null);
        const targetUrl = isHttps && app.publicUrl ? app.publicUrl : (localTarget || app.publicUrl);
        if (!targetUrl) continue;
        const tile = document.createElement('div');
        tile.className = 'app-tile';
        const n = document.createElement('div');
        n.className = 'app-tile-name';
        n.textContent = app.name;
        const u = document.createElement('div');
        u.className = 'app-tile-url';
        u.textContent = targetUrl;
        tile.appendChild(n);
        tile.appendChild(u);
        tile.onclick = () => invoke('navigate_tab', { tabId: null, url: targetUrl });
        grid.appendChild(tile);
      }
    }

    $('ntTpSection').classList.toggle('hidden', !tpOn);
    const wfGrid = $('ntWorkflowsGrid');
    wfGrid.innerHTML = '';
    if (tpOn) {
      const workflows = (tpSnap && tpSnap.workflows) || [];
      if (!workflows.length) {
        const msg = document.createElement('div');
        msg.className = 'muted';
        msg.textContent = tpSnap && tpSnap.connected
          ? 'No saved workflows in TabPaladin yet.'
          : 'No saved workflows in TabPaladin yet.';
        wfGrid.appendChild(msg);
      } else {
        for (const wf of workflows) {
          const card = document.createElement('div');
          card.className = 'wf-card';
          const info = document.createElement('div');
          info.style.minWidth = '0';
          const t = document.createElement('div');
          t.className = 'app-tile-name';
          t.textContent = wf.title;
          const c = document.createElement('div');
          c.className = 'app-tile-url';
          c.textContent = `${(wf.tabs || []).length} tabs`;
          info.appendChild(t);
          info.appendChild(c);

          const btn = document.createElement('button');
          btn.className = 'btn btn-cyan btn-sm';
          btn.textContent = 'Open Lazy';
          btn.onclick = () => invoke('tabpaladin_open_workflow', { workflowId: wf.id, wakeFirst: false }).catch(alert);
          card.appendChild(info);
          card.appendChild(btn);
          wfGrid.appendChild(card);
        }
      }
    }

    const closed = state.recentClosed || [];
    $('ntClosedSection').style.display = closed.length ? '' : 'none';
    const closedList = $('ntClosedList');
    closedList.innerHTML = '';
    for (const item of closed.slice(0, 6)) {
      const row = document.createElement('div');
      row.className = 'closed-row';
      const title = document.createElement('span');
      title.textContent = item.title || item.url;
      const urlSpan = document.createElement('span');
      urlSpan.className = 'app-tile-url';
      urlSpan.textContent = item.url;
      row.appendChild(title);
      row.appendChild(urlSpan);
      row.onclick = () => invoke('create_tab', { url: item.url, groupId: item.groupId || null, lazy: false });
      closedList.appendChild(row);
    }
  }

  $('ntSearchForm').onsubmit = (e) => {
    e.preventDefault();
    const val = $('ntSearchInput').value.trim();
    if (val) invoke('navigate_tab', { tabId: null, url: val });
  };
  $('ntModeBtn').onclick = () => invoke('switch_connection_mode', { mode: null });
  $('ntOpenFullHome').onclick = () => invoke('go_home');
  $('ntTpSidebar').onclick = () => invoke('set_sidebar', { open: true, panel: 'tabpaladin' });
  $('ntTpSync').onclick = async () => {
    try {
      tpSnap = await invoke('tabpaladin_sync');
      render();
    } catch (e) {
      invoke('set_sidebar', { open: true, panel: 'tabpaladin' });
    }
  };

  listen('browser:state', (e) => {
    const prevHome = state && state.homeConnected;
    state = e.payload;
    if (config && state && state.mode) config.mode = state.mode;
    if (state && state.homeConnected !== prevHome) {
      invoke('get_browser_config').then((cfg) => { config = cfg; render(); }).catch(() => render());
    } else {
      render();
    }
  });
  listen('tabpaladin:updated', (e) => { tpSnap = e.payload; render(); });

  Promise.all([
    invoke('get_browser_state'),
    invoke('get_browser_config'),
    invoke('tabpaladin_status'),
  ]).then(([st, cfg, tp]) => {
    state = st;
    config = cfg;
    tpSnap = tp;
    render();
  });
})();
