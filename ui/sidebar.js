(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  let browserState = null;
  let browserConfig = null;
  let tpSnap = null;
  let bwStatus = null;
  let bwMatches = [];
  let bwSearchResults = [];
  let tabMedia = [];
  let downloadJobs = [];
  let currentProbe = null;
  let probingUrl = '';
  let adblockStats = null;
  let currentPanel = 'bitwarden';
  let totpTimers = {};

  const $ = (id) => document.getElementById(id);

  function homeConnected() {
    return Boolean(browserState && browserState.homeConnected);
  }

  function tabpaladinConnected() {
    return Boolean(browserState && browserState.tabpaladinConnected);
  }

  function syncRailAndMode() {
    const root = $('sidebarRoot');
    const tpSplit = Boolean(browserState && browserState.tpPanelOpen);
    if (root) root.classList.toggle('rail-only', tpSplit);
    document.querySelectorAll('.rail-btn[data-panel]').forEach((b) => {
      if (tpSplit) {
        b.classList.toggle('active', b.dataset.panel === 'tabpaladin');
      } else {
        b.classList.toggle('active', b.dataset.panel === currentPanel);
      }
    });
  }

  // Real site icons on the rail for Home, TabPaladin and Bitwarden.
  let serviceIconsFor = '';
  function loadServiceIcons() {
    const key = `${homeConnected()}|${tabpaladinConnected()}|${(browserState && browserState.mode) || ''}`;
    if (key === serviceIconsFor) return;
    serviceIconsFor = key;
    invoke('get_service_icons')
      .then((icons) => {
        for (const panel of ['apps', 'tabpaladin', 'bitwarden']) {
          const btn = document.querySelector(`.rail-btn[data-panel="${panel}"]`);
          const uri = icons && icons[panel];
          if (!btn || !uri) continue;
          const img = document.createElement('img');
          img.src = uri;
          img.alt = '';
          img.className = 'rail-icon';
          img.draggable = false;
          btn.textContent = '';
          btn.appendChild(img);
        }
      })
      .catch(() => {
        serviceIconsFor = '';
      });
  }

  function syncIntegrationVisibility() {
    loadServiceIcons();
    const homeOn = homeConnected();
    const tpOn = tabpaladinConnected();
    const appsBtn = document.querySelector('.rail-btn[data-panel="apps"]');
    const tpBtn = document.querySelector('.rail-btn[data-panel="tabpaladin"]');
    // The edition for everyone has no Home and no TabPaladin server.
    const pub = Boolean(browserState && browserState.publicEdition);
    $('cfgHomeCard').classList.toggle('hidden', pub);
    $('cfgTpBuiltinRow').classList.toggle('hidden', pub);
    if (pub) $('cfgTpAuthBox').classList.add('hidden');
    if (appsBtn) appsBtn.classList.toggle('hidden', !homeOn);
    if (tpBtn) tpBtn.classList.toggle('hidden', !tpOn);
    if ((currentPanel === 'apps' && !homeOn) || (currentPanel === 'tabpaladin' && !tpOn)) {
      setPanel('settings');
    }
  }

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  }

  function activeTab() {
    if (!browserState || !browserState.tabs) return null;
    return browserState.tabs.find((t) => t.id === browserState.activeTabId) || null;
  }

  function activeHost() {
    const act = activeTab();
    if (!act) return '';
    try {
      return new URL(act.url).hostname.toLowerCase();
    } catch (_) {
      return '';
    }
  }

  function setPanel(name) {
    let next = name || 'bitwarden';
    if ((next === 'apps' && !homeConnected()) || (next === 'tabpaladin' && !tabpaladinConnected())) {
      next = 'settings';
    }
    currentPanel = next;
    document.querySelectorAll('.panel').forEach((p) => {
      p.classList.toggle('hidden', p.id !== 'panel-' + currentPanel);
    });
    document.querySelectorAll('.rail-btn[data-panel]').forEach((b) => {
      b.classList.toggle('active', b.dataset.panel === currentPanel);
    });
    syncRailAndMode();
    refreshPanelData();
  }

  document.querySelectorAll('.rail-btn[data-panel]').forEach((b) => {
    if (b.dataset.panel === 'tabpaladin') {
      b.onclick = () => invoke('toggle_tp_panel', { open: null }).catch(console.error);
      b.oncontextmenu = (e) => {
        e.preventDefault();
        invoke('open_tabpaladin_tab').catch(console.error);
      };
    } else {
      b.onclick = () => invoke('set_sidebar', { open: true, panel: b.dataset.panel });
    }
  });
  $('btnCollapseSidebar').onclick = () => invoke('set_sidebar', { open: false, panel: null });

  async function refreshPanelData() {
    if (currentPanel === 'tabpaladin') renderTabPaladin();
    if (currentPanel === 'apps') renderApps();
    if (currentPanel === 'bitwarden') await refreshBitwarden();
    if (currentPanel === 'media') await refreshMediaAndDownloads();
    if (currentPanel === 'shield') await refreshShield();
    if (currentPanel === 'settings') await refreshSettings();
  }

  // ---------------- TabPaladin ----------------
  function effectiveMode() {
    return (browserState && browserState.mode) || (browserConfig && browserConfig.mode) || 'local';
  }

  // Where TabPaladin is: Vesper's own on this computer, or the server.
  function tabpaladinUrl() {
    const cfg = browserConfig;
    if (!cfg) return '';
    if (cfg.tabpaladinBuiltin) return cfg.tabpaladinBuiltinPort ? `http://127.0.0.1:${cfg.tabpaladinBuiltinPort}` : '';
    return effectiveMode() === 'https' ? cfg.tabpaladinHttpsUrl : cfg.tabpaladinLocalUrl;
  }

  function renderTabPaladin() {
    const cfg = browserConfig;
    const tpUrl = tabpaladinUrl();
    $('tpServerLabel').textContent = tpUrl ? `Server: ${tpUrl}` : '';
    $('tpDisconnectBtn').classList.toggle('hidden', Boolean(cfg && cfg.tabpaladinBuiltin));

    const connected = Boolean(tpSnap && tpSnap.connected);
    $('tpAuthBox').classList.toggle('hidden', connected);
    $('tpConnectedBox').classList.toggle('hidden', !connected);
    if (connected) {
      $('tpUserLabel').textContent = browserConfig && browserConfig.tabpaladinBuiltin ? 'On this computer' : tpSnap.username ? `@${tpSnap.username}` : 'Connected';
      $('tpSyncMeta').textContent = `${(tpSnap.workflows || []).length} workflows · ${(tpSnap.bookmarks || []).length} bookmarks · synced ${tpSnap.lastSynced || ''}`;
    }

    // Open Tab Groups
    const openGroupsEl = $('tpOpenGroupsList');
    openGroupsEl.innerHTML = '';
    const groups = (browserState && browserState.groups) || [];
    if (!groups.length) {
      openGroupsEl.appendChild(el('p', 'muted small', 'No open tab groups yet. Open a workflow below or right-click a tab.'));
    } else {
      for (const g of groups) {
        const tabsInG = (browserState.tabs || []).filter((t) => t.groupId === g.id);
        const sleepCount = tabsInG.filter((t) => t.sleeping).length;
        const box = el('div', 'item-box');
        const head = el('div', 'row between');
        const title = el('span', 'item-title', `${g.title} (${tabsInG.length})`);
        title.style.color = g.color || '#7dd3fc';
        head.appendChild(title);
        head.appendChild(el('span', 'muted small', `☾ ${sleepCount}/${tabsInG.length}`));
        box.appendChild(head);

        const actions = el('div', 'row');
        const unloadBtn = el('button', 'btn btn-cyan btn-sm', 'Unload RAM');
        unloadBtn.onclick = () => invoke('unload_group', { groupId: g.id });
        actions.appendChild(unloadBtn);

        if (g.workflowId) {
          const updBtn = el('button', g.dirty ? 'btn btn-primary btn-sm' : 'btn btn-sm', g.dirty ? 'Update ●' : 'Synced ✓');
          updBtn.onclick = async () => {
            try {
              tpSnap = await invoke('tabpaladin_update_workflow', { groupId: g.id });
              renderTabPaladin();
            } catch (e) {
              alert(String(e));
            }
          };
          actions.appendChild(updBtn);
        } else {
          const saveBtn = el('button', 'btn btn-primary btn-sm', 'Save Workflow');
          saveBtn.onclick = async () => {
            try {
              tpSnap = await invoke('tabpaladin_save_group_as_workflow', { title: g.title, groupId: g.id });
              renderTabPaladin();
            } catch (e) {
              alert(String(e));
            }
          };
          actions.appendChild(saveBtn);
        }

        const closeBtn = el('button', 'btn btn-danger btn-sm', 'Close');
        closeBtn.onclick = () => invoke('close_group', { groupId: g.id });
        actions.appendChild(closeBtn);
        box.appendChild(actions);
        openGroupsEl.appendChild(box);
      }
    }

    // Saved TabPaladin Workflows
    const wfEl = $('tpWorkflowsList');
    wfEl.innerHTML = '';
    const workflows = (tpSnap && tpSnap.workflows) || [];
    if (!workflows.length) {
      wfEl.appendChild(el('p', 'muted small', connected ? 'No saved workflows found.' : 'Connect TabPaladin above to see saved workflows.'));
    } else {
      for (const wf of workflows) {
        const box = el('div', 'item-box');
        const row = el('div', 'row between');
        const left = el('div');
        left.style.minWidth = '0';
        left.appendChild(el('div', 'item-title', wf.title));
        left.appendChild(el('div', 'item-sub', `${(wf.tabs || []).length} tabs (opens favicon-only · 0 RAM)`));
        row.appendChild(left);

        const openBtn = el('button', 'btn btn-cyan btn-sm', 'Open Lazy');
        openBtn.onclick = () => invoke('tabpaladin_open_workflow', { workflowId: wf.id, wakeFirst: false }).catch(alert);
        row.appendChild(openBtn);
        box.appendChild(row);
        wfEl.appendChild(box);
      }
    }

    // Bookmarks search
    renderTpBookmarks();
  }

  function renderTpBookmarks() {
    const bmEl = $('tpBookmarksList');
    bmEl.innerHTML = '';
    const all = (tpSnap && tpSnap.bookmarks) || [];
    const q = ($('tpBookmarkSearch').value || '').trim().toLowerCase();
    const filtered = all.filter((b) => !q || b.title.toLowerCase().includes(q) || b.url.toLowerCase().includes(q) || b.folderPath.toLowerCase().includes(q)).slice(0, 40);
    if (!filtered.length) {
      bmEl.appendChild(el('p', 'muted small', all.length ? 'No matching bookmarks.' : 'No synced bookmarks yet.'));
      return;
    }
    for (const bm of filtered) {
      const box = el('div', 'item-box');
      box.style.cursor = 'pointer';
      box.appendChild(el('div', 'item-title', bm.title));
      box.appendChild(el('div', 'item-sub', `${bm.folderPath || 'Bookmarks'} · ${bm.url}`));
      box.onclick = () => invoke('create_tab', { url: bm.url, groupId: null, lazy: false });
      bmEl.appendChild(box);
    }
  }

  $('tpBookmarkSearch').oninput = renderTpBookmarks;
  $('tpSyncBtn').onclick = async () => {
    try {
      $('tpAuthErr').classList.add('hidden');
      tpSnap = await invoke('tabpaladin_sync');
      renderTabPaladin();
    } catch (e) {
      $('tpAuthErr').textContent = String(e);
      $('tpAuthErr').classList.remove('hidden');
    }
  };
  $('tpOpenWebBtn').onclick = () => {
    const tpUrl = tabpaladinUrl();
    if (tpUrl) invoke('create_tab', { url: tpUrl, groupId: null, lazy: false });
  };
  $('tpLoginBtn').onclick = async () => {
    try {
      $('tpAuthErr').classList.add('hidden');
      tpSnap = await invoke('tabpaladin_login', {
        username: $('tpUserInput').value.trim(),
        password: $('tpPassInput').value,
      });
      $('tpPassInput').value = '';
      renderTabPaladin();
    } catch (e) {
      $('tpAuthErr').textContent = String(e);
      $('tpAuthErr').classList.remove('hidden');
    }
  };
  $('tpTokenSaveBtn').onclick = async () => {
    try {
      $('tpAuthErr').classList.add('hidden');
      tpSnap = await invoke('tabpaladin_set_token', { token: $('tpTokenInput').value.trim() });
      $('tpTokenInput').value = '';
      renderTabPaladin();
    } catch (e) {
      $('tpAuthErr').textContent = String(e);
      $('tpAuthErr').classList.remove('hidden');
    }
  };
  $('tpDisconnectBtn').onclick = async () => {
    tpSnap = await invoke('tabpaladin_disconnect');
    renderTabPaladin();
  };
  $('tpSaveAllBtn').onclick = async () => {
    const name = prompt('Workflow name:', 'Session ' + new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }));
    if (!name || !name.trim()) return;
    try {
      tpSnap = await invoke('tabpaladin_save_group_as_workflow', { title: name.trim(), groupId: null });
      renderTabPaladin();
    } catch (e) {
      alert(String(e));
    }
  };

  // ---------------- Home Apps ----------------
  function renderApps() {
    if (!browserConfig) return;
    const isHttps = effectiveMode() === 'https';
    $('appsModeBtn').textContent = isHttps ? 'HTTPS' : 'LAN';
    if (browserState) {
      $('appsRamText').textContent = `${browserState.sleepingCount} sleeping (0 RAM) · ${browserState.awakeCount} awake`;
    }
    let lanHost = '';
    try { lanHost = new URL(browserConfig.homeLocalUrl).hostname || ''; } catch (_) {}

    const grid = $('appsGrid');
    grid.innerHTML = '';
    for (const app of browserConfig.apps || []) {
      const localTarget = app.localUrl || (lanHost && app.port ? `http://${lanHost}:${app.port}` : null);
      const targetUrl = isHttps && app.publicUrl ? app.publicUrl : (localTarget || app.publicUrl);
      if (!targetUrl) continue;
      const row = el('div', 'app-row');
      const left = el('div');
      left.appendChild(el('div', 'item-title', app.name));
      left.appendChild(el('div', 'item-sub', targetUrl));
      row.appendChild(left);
      row.appendChild(el('span', 'pill', app.lanOnly && isHttps ? 'LAN' : (app.port ? `:${app.port}` : 'WEB')));
      row.onclick = () => invoke('create_tab', { url: targetUrl, groupId: null, lazy: false });
      grid.appendChild(row);
    }
  }
  $('appsModeBtn').onclick = () => invoke('switch_connection_mode', { mode: null });

  // ---------------- Bitwarden ----------------
  async function refreshBitwarden() {
    bwStatus = await invoke('bitwarden_status');
    const st = bwStatus;
    $('bwServerInput').value = $('bwServerInput').value || st.serverUrl || 'https://vault.bitwarden.com';
    $('bwEmailInput').value = $('bwEmailInput').value || st.email || '';
    $('bwLoginBox').classList.toggle('hidden', st.loggedIn);
    $('bwUnlockBox').classList.toggle('hidden', !(st.loggedIn && !st.unlocked));
    $('bwVaultBox').classList.toggle('hidden', !(st.loggedIn && st.unlocked));
    $('bwSyncBtn').classList.toggle('hidden', !(st.loggedIn && st.unlocked));
    $('bwLockBtn').classList.toggle('hidden', !(st.loggedIn && st.unlocked));
    $('bw2faWrap').classList.toggle('hidden', !st.twoFactorRequired);
    if (st.twoFactorRequired && Array.isArray(st.twoFactorProviders) && st.twoFactorProviders.length) {
      const firstProvider = st.twoFactorProviders[0];
      $('bw2faProvider').value = firstProvider;
      $('bw2faProvider').classList.toggle('hidden', firstProvider === 'new_device');
      $('bw2faHint').textContent = firstProvider === 'new_device'
        ? 'New Device Verification — enter the email code from Bitwarden'
        : '2FA Required — enter verification code (0=App, 1=Email)';
    } else {
      $('bw2faProvider').classList.remove('hidden');
    }
    if (st.loggedIn && !st.unlocked) {
      $('bwLockedEmail').textContent = `${st.email} · ${st.serverUrl}`;
    }
    if (st.unlocked) {
      $('bwVaultCount').textContent = `${st.cipherCount} logins`;
      bwMatches = await invoke('bitwarden_list_matches', { url: activeTab() ? activeTab().url : '' });
      bwSearchResults = await invoke('bitwarden_search', { query: $('bwSearchInput').value || '' });
      renderBitwardenLists();
    }
  }

  function renderCipherRow(c) {
    const box = el('div', 'item-box');
    const top = el('div', 'row between');
    const info = el('div');
    info.style.minWidth = '0';
    info.appendChild(el('div', 'item-title', c.name || 'Login'));
    info.appendChild(el('div', 'item-sub', c.username || '(no username)'));
    top.appendChild(info);
    const fillBtn = el('button', 'btn btn-primary btn-sm', 'Autofill');
    fillBtn.onclick = () => invoke('bitwarden_autofill_active_tab', { cipherId: c.id }).catch(alert);
    top.appendChild(fillBtn);
    box.appendChild(top);

    const actions = el('div', 'row');
    const copyU = el('button', 'btn btn-sm', 'User');
    copyU.onclick = async () => {
      const val = await invoke('bitwarden_copy_field', { cipherId: c.id, field: 'username' });
      await navigator.clipboard.writeText(val);
    };
    const copyP = el('button', 'btn btn-sm', 'Pass');
    copyP.onclick = async () => {
      const val = await invoke('bitwarden_copy_field', { cipherId: c.id, field: 'password' });
      await navigator.clipboard.writeText(val);
    };
    actions.appendChild(copyU);
    actions.appendChild(copyP);

    if (c.hasTotp) {
      const totpBtn = el('button', 'btn btn-cyan btn-sm', 'TOTP');
      const totpOut = el('span', 'totp-box hidden');
      totpBtn.onclick = async () => {
        try {
          const res = await invoke('bitwarden_get_totp', { cipherId: c.id });
          totpOut.textContent = `${res.code} (${res.secondsRemaining}s)`;
          totpOut.classList.remove('hidden');
          await navigator.clipboard.writeText(res.code);
        } catch (e) {
          alert(String(e));
        }
      };
      actions.appendChild(totpBtn);
      actions.appendChild(totpOut);
    }
    box.appendChild(actions);
    return box;
  }

  function renderBitwardenLists() {
    const mEl = $('bwMatchesList');
    mEl.innerHTML = '';
    if (!bwMatches.length) {
      mEl.appendChild(el('p', 'muted small', 'No matching logins for this host. Search below to autofill manually.'));
    } else {
      for (const c of bwMatches) mEl.appendChild(renderCipherRow(c));
    }

    const sEl = $('bwSearchList');
    sEl.innerHTML = '';
    for (const c of bwSearchResults.slice(0, 25)) sEl.appendChild(renderCipherRow(c));
  }

  $('bwSearchInput').oninput = async () => {
    if (bwStatus && bwStatus.unlocked) {
      bwSearchResults = await invoke('bitwarden_search', { query: $('bwSearchInput').value || '' });
      renderBitwardenLists();
    }
  };
  $('bwLoginBtn').onclick = async () => {
    try {
      $('bwErr').classList.add('hidden');
      $('bwLoginBtn').disabled = true;
      bwStatus = await invoke('bitwarden_login', {
        serverUrl: $('bwServerInput').value.trim(),
        email: $('bwEmailInput').value.trim(),
        masterPassword: $('bwPassInput').value,
        twoFactorProvider: $('bw2faWrap').classList.contains('hidden') ? null : $('bw2faProvider').value.trim(),
        twoFactorToken: $('bw2faWrap').classList.contains('hidden') ? null : $('bw2faCode').value.trim(),
      });
      if (bwStatus && bwStatus.loggedIn) {
        $('bwPassInput').value = '';
        $('bw2faCode').value = '';
      }
      await refreshBitwarden();
      if (bwStatus && bwStatus.twoFactorRequired && !bwStatus.loggedIn) {
        $('bw2faCode').focus();
      }
    } catch (e) {
      $('bwErr').textContent = String(e);
      $('bwErr').classList.remove('hidden');
    } finally {
      $('bwLoginBtn').disabled = false;
    }
  };
  $('bwUnlockBtn').onclick = async () => {
    try {
      $('bwUnlockErr').classList.add('hidden');
      await invoke('bitwarden_unlock', { masterPassword: $('bwUnlockPass').value });
      $('bwUnlockPass').value = '';
      await refreshBitwarden();
    } catch (e) {
      $('bwUnlockErr').textContent = String(e);
      $('bwUnlockErr').classList.remove('hidden');
    }
  };
  $('bwLockBtn').onclick = () => invoke('bitwarden_lock').then(refreshBitwarden);
  $('bwLogoutBtn').onclick = () => invoke('bitwarden_logout').then(refreshBitwarden);
  $('bwSyncBtn').onclick = () => invoke('bitwarden_sync').then(refreshBitwarden).catch(alert);
  $('bwGenBtn').onclick = async () => {
    $('bwGenOut').value = await invoke('bitwarden_generate_password', { length: 20 });
  };
  $('bwGenCopy').onclick = () => {
    if ($('bwGenOut').value) navigator.clipboard.writeText($('bwGenOut').value);
  };

  // ---------------- Media & Downloads ----------------
  function showMediaErr(msg) {
    const errEl = $('mediaErr');
    if (!errEl) return;
    if (msg) {
      errEl.textContent = String(msg);
      errEl.classList.remove('hidden');
    } else {
      errEl.textContent = '';
      errEl.classList.add('hidden');
    }
  }

  function isProbeableSite(url) {
    return /(youtube\.com\/(watch|shorts)|youtu\.be\/|x\.com\/|twitter\.com\/|instagram\.com\/|tiktok\.com\/|vimeo\.com\/|twitch\.tv\/)/i.test(url || '');
  }

  function formatDuration(secs) {
    if (!Number.isFinite(secs) || secs <= 0) return '';
    const h = Math.floor(secs / 3600);
    const m = Math.floor((secs % 3600) / 60);
    const s = Math.floor(secs % 60);
    return h > 0
      ? `${h}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
      : `${m}:${String(s).padStart(2, '0')}`;
  }

  function renderProbe() {
    const box = $('mediaProbeBox');
    if (!box) return;
    box.innerHTML = '';
    const act = activeTab();
    if (!act || (!currentProbe && !probingUrl)) {
      box.classList.add('hidden');
      return;
    }
    if (probingUrl && (!currentProbe || currentProbe.url !== act.url)) {
      box.classList.remove('hidden');
      box.appendChild(el('p', 'muted small', 'Scanning available video resolutions…'));
      return;
    }
    if (!currentProbe || currentProbe.url !== act.url) {
      box.classList.add('hidden');
      return;
    }

    box.classList.remove('hidden');
    const card = el('div', 'item-box' + (picked && picked.ytdlp ? ' picked' : ''));
    card.appendChild(el('div', 'item-title', currentProbe.title || act.title));

    const badges = el('div', 'media-badges');
    if (currentProbe.uploader) badges.appendChild(el('span', 'media-meta-badge', currentProbe.uploader));
    const dur = formatDuration(currentProbe.durationSecs);
    if (dur) badges.appendChild(el('span', 'media-meta-badge', dur));
    if (currentProbe.isLive) badges.appendChild(el('span', 'media-meta-badge live', 'LIVE'));
    const maxH = (currentProbe.formats || []).reduce((mx, f) => Math.max(mx, f.height || 0), 0);
    if (maxH > 0) badges.appendChild(el('span', 'media-meta-badge master', `Up to ${maxH}p`));
    card.appendChild(badges);

    let sel = null;
    if (currentProbe.formats && currentProbe.formats.length) {
      sel = document.createElement('select');
      sel.className = 'input';
      for (const f of currentProbe.formats) {
        const opt = document.createElement('option');
        opt.value = JSON.stringify({ selector: f.formatSelector, audioOnly: Boolean(f.audioOnly) });
        opt.textContent = f.label;
        sel.appendChild(opt);
      }
      card.appendChild(sel);
    }

    const dlBtn = el('button', 'btn btn-primary btn-sm', 'Download Selected Format');
    dlBtn.onclick = () => {
      showMediaErr('');
      let formatSelector = null;
      let audioOnly = false;
      if (sel && sel.value) {
        try {
          const parsed = JSON.parse(sel.value);
          formatSelector = parsed.selector || null;
          audioOnly = Boolean(parsed.audioOnly);
        } catch (_) {}
      }
      invoke('download_with_ytdlp', {
        tabId: act.id,
        url: act.url,
        title: currentProbe.title || act.title,
        formatSelector,
        audioOnly,
      }).catch(showMediaErr);
    };
    card.appendChild(dlBtn);
    box.appendChild(card);
  }

  async function scanActiveFormats(force) {
    const act = activeTab();
    if (!act || !act.url || !act.url.startsWith('http')) return;
    if (!force && currentProbe && currentProbe.url === act.url) {
      renderProbe();
      return;
    }
    probingUrl = act.url;
    renderProbe();
    try {
      const res = await invoke('probe_tab_media', { url: act.url });
      if (activeTab() && activeTab().url === act.url) {
        currentProbe = res;
      }
    } catch (e) {
      if (force) showMediaErr(e);
    } finally {
      if (probingUrl === act.url) probingUrl = '';
      renderProbe();
    }
  }

  async function refreshMediaAndDownloads() {
    showMediaErr('');
    const act = activeTab();
    tabMedia = act ? await invoke('get_tab_media', { tabId: act.id }) : [];
    downloadJobs = await invoke('get_downloads');
    await scanPageVideos();
    let ytdlpReady = false;
    try {
      const tools = await invoke('get_media_tools_status');
      ytdlpReady = Boolean(tools && tools.ytdlpInstalled);
      $('ytdlpInstallBanner').classList.toggle('hidden', ytdlpReady);
    } catch (_) {}
    renderMedia();
    renderDownloads();
    renderProbe();
    if (ytdlpReady && act && isProbeableSite(act.url) && (!currentProbe || currentProbe.url !== act.url)) {
      scanActiveFormats(false);
    }
  }

  // The videos on the page (as the page sees them), the one picked there, and the folded ads.
  let pageVideos = [];
  let picked = null; // { id, sure, note }
  let picking = false;
  let adsOpen = false;
  let mediaShape = '';
  const chosenQuality = {};

  // One scan at a time: a second would throw away what the first one is collecting.
  let scanning = null;
  function scanPageVideos() {
    if (!scanning) scanning = doScan().finally(() => { scanning = null; });
    return scanning;
  }

  async function doScan() {
    const act = activeTab();
    if (!act || !act.url || !act.url.startsWith('http')) {
      pageVideos = [];
      return;
    }
    try {
      const videos = await invoke('scan_page_videos', { tabId: act.id });
      if (activeTab() && activeTab().id === act.id) pageVideos = videos;
    } catch (_) {
      pageVideos = [];
    }
  }

  function rankedMedia() {
    return window.mediaRank.rankMedia(tabMedia, pageVideos, picked && picked.id);
  }

  function shapeOf(ranked) {
    const row = (r) => [r.m.id, r.onScreen, r.why, Math.round(r.duration || 0)];
    return JSON.stringify([ranked.shown.map(row), ranked.ads.map(row)]);
  }

  function mediaItem(row) {
    const m = row.m;
    const isPicked = picked && picked.id === m.id;
    const box = el('div', 'item-box' + (isPicked ? ' picked' : ''));
    box.appendChild(el('div', 'item-title', m.title));
    const badges = el('div', 'media-badges');
    if (isPicked) badges.appendChild(el('span', 'media-meta-badge', picked.sure ? 'PICKED' : 'BEST GUESS'));
    else if (row.onScreen) badges.appendChild(el('span', 'media-meta-badge master', 'ON SCREEN'));
    badges.appendChild(el('span', 'media-meta-badge' + (m.isMaster ? ' master' : ''), m.mediaKind.toUpperCase()));
    if (m.isLive) badges.appendChild(el('span', 'media-meta-badge live', 'LIVE'));
    if (m.resolutionHint && m.resolutionHint.toUpperCase() !== 'LIVE') {
      badges.appendChild(el('span', 'media-meta-badge', m.resolutionHint));
    }
    if (!m.isLive && row.duration) badges.appendChild(el('span', 'media-meta-badge', formatDuration(row.duration)));
    if (m.sizeBytes) badges.appendChild(el('span', 'media-meta-badge', `${(m.sizeBytes / (1024 * 1024)).toFixed(1)} MB`));
    box.appendChild(badges);
    box.appendChild(el('div', 'item-sub', (row.why ? `${row.why} · ` : '') + (m.hostLabel || m.url)));

    let selectEl = null;
    if (m.variants && m.variants.length) {
      selectEl = document.createElement('select');
      selectEl.className = 'input';
      const masterOpt = document.createElement('option');
      masterOpt.value = '';
      masterOpt.textContent = `Best (${m.variants[0].label}) · ${m.variants.length} qualities`;
      selectEl.appendChild(masterOpt);
      for (const v of m.variants) {
        const opt = document.createElement('option');
        opt.value = v.url;
        opt.textContent = v.label;
        selectEl.appendChild(opt);
      }
      // The list is rebuilt as videos turn up; keep the quality that was chosen.
      if (m.variants.some((v) => v.url === chosenQuality[m.id])) selectEl.value = chosenQuality[m.id];
      selectEl.onchange = () => {
        chosenQuality[m.id] = selectEl.value;
      };
      box.appendChild(selectEl);
    }

    const buttons = el('div', 'row');
    const dlBtn = el('button', 'btn btn-primary btn-sm', m.isLive ? '● Record' : 'Download');
    dlBtn.onclick = () => {
      showMediaErr('');
      const chosen = selectEl && selectEl.value ? selectEl.value : null;
      invoke('start_media_download', { mediaId: m.id, variantUrl: chosen, customFilename: null }).catch(showMediaErr);
    };
    const mpvBtn = el('button', 'btn btn-cyan btn-sm', '▶ Play in libmpv');
    mpvBtn.onclick = () => {
      showMediaErr('');
      const chosen = selectEl && selectEl.value ? selectEl.value : null;
      invoke('play_media_in_libmpv', { mediaId: m.id, variantUrl: chosen }).catch(showMediaErr);
    };
    buttons.appendChild(dlBtn);
    buttons.appendChild(mpvBtn);
    box.appendChild(buttons);
    return box;
  }

  function renderMedia() {
    const listEl = $('mediaList');
    listEl.innerHTML = '';
    const act = activeTab();
    const isSocialOrYt = act && isProbeableSite(act.url);
    $('mediaHint').textContent = !act
      ? 'Open a web page and play a video to detect streams.'
      : isSocialOrYt
        ? `Adaptive video formats scanned via yt-dlp on ${act.title}`
        : `Detected streams on ${act.title}`;

    let note = '';
    if (picked && picked.ytdlp) note = 'This site is downloaded through yt-dlp: choose a format below.';
    else if (picked && picked.id === null) note = 'That video isn\'t in the list. Play it for a few seconds and pick it again, or try "yt-dlp Page".';
    else if (picked && !picked.sure) note = 'This player hides the file address, so the marked one is a best guess.';
    $('pickNote').textContent = note;
    $('pickNote').classList.toggle('hidden', !note);

    const ranked = rankedMedia();
    mediaShape = shapeOf(ranked);
    if (!tabMedia.length) {
      if (!isSocialOrYt) {
        listEl.appendChild(el('p', 'muted small', 'No streams detected on this tab yet. Start playing a video or click "Scan Formats".'));
      }
      return;
    }
    for (const row of ranked.shown) listEl.appendChild(mediaItem(row));
    if (ranked.ads.length) {
      const count = ranked.ads.length;
      const toggle = el('button', 'ads-toggle', `${adsOpen ? '▾' : '▸'} ${count} likely ad${count === 1 ? '' : 's'}`);
      toggle.onclick = () => {
        adsOpen = !adsOpen;
        renderMedia();
      };
      listEl.appendChild(toggle);
      if (adsOpen) for (const row of ranked.ads) listEl.appendChild(mediaItem(row));
    }
  }

  // What's on the page changes under the panel (a preroll ends, another video starts). Rebuild
  // only when that changes the list, so an open quality menu isn't closed for nothing.
  async function followPage() {
    await scanPageVideos();
    if (currentPanel === 'media' && shapeOf(rankedMedia()) !== mediaShape) renderMedia();
  }

  setInterval(() => {
    if (currentPanel === 'media' && browserState && browserState.sidebarOpen && !picking) followPage();
  }, 3000);

  async function pickOnPage() {
    const act = activeTab();
    if (!act || !act.url || !act.url.startsWith('http')) {
      showMediaErr('Open a web page first.');
      return;
    }
    showMediaErr('');
    picked = null;
    picking = true;
    let video = null;
    let failed = null;
    try {
      // The panel floats over the left of the page, so it steps aside.
      await invoke('set_sidebar', { open: false, panel: null });
      video = await invoke('pick_page_video', { tabId: act.id });
    } catch (e) {
      failed = e;
    }
    picking = false;
    if (!activeTab() || activeTab().id !== act.id) return;
    const now = await invoke('get_browser_state');
    // Opened on something else in the meantime: leave it there.
    if (now.sidebarOpen && now.sidebarPanel !== 'media') return;
    if (!now.sidebarOpen) await invoke('set_sidebar', { open: true, panel: 'media' });
    await refreshMediaAndDownloads();
    if (failed) showMediaErr(failed);
    if (!video) return;
    const match = window.mediaRank.bestMatch(video, tabMedia);
    // On the sites yt-dlp handles, the video pointed at is the one its format box is about.
    picked = match ? { id: match.m.id, sure: match.sure } : { id: null, ytdlp: isProbeableSite(act.url) };
    renderMedia();
    renderProbe();
    const box = $('mediaList').querySelector('.item-box.picked');
    if (box) box.scrollIntoView({ block: 'nearest' });
  }

  // Progress updates arrive every second while recording. Rebuild the list only when its shape
  // changes (jobs added/removed, a status change); otherwise patch text in place so the buttons
  // under the mouse are not replaced mid-click.
  let lastDlShape = '';
  function dlSize(bytes) {
    if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
    if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
    return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  }
  function dlSubText(j) {
    const got = j.downloadedBytes || 0;
    const busy = ['downloading', 'muxing', 'waiting', 'queued', 'paused', 'confirm'].includes(j.status);
    let size = '';
    if (busy && j.totalBytes) size = `${dlSize(got)} of ${dlSize(j.totalBytes)}`;
    else if (got) size = dlSize(got);
    return `${size ? size + ' · ' : ''}${j.speedText}${j.error ? ' — ' + j.error : ''}`;
  }
  function renderDownloads() {
    const dlEl = $('downloadsList');
    const shape = downloadJobs.map((j) => `${j.id}:${j.status}:${j.progressPct != null}:${j.canResume}`).join('|');
    if (shape === lastDlShape && downloadJobs.length) {
      for (const j of downloadJobs) {
        const box = dlEl.querySelector(`[data-job-id="${j.id}"]`);
        if (!box) continue;
        const sub = box.querySelector('.item-sub');
        const txt = dlSubText(j);
        if (sub && sub.textContent !== txt) {
          sub.textContent = txt;
          sub.title = txt;
        }
        const fill = box.querySelector('.progress-fill');
        if (fill && j.progressPct != null) fill.style.width = `${Math.max(0, Math.min(100, j.progressPct))}%`;
      }
      return;
    }
    lastDlShape = shape;
    dlEl.innerHTML = '';
    if (!downloadJobs.length) {
      dlEl.appendChild(el('p', 'muted small', 'No downloads yet.'));
      return;
    }
    for (const j of downloadJobs) {
      const box = el('div', 'item-box');
      box.dataset.jobId = j.id;
      const top = el('div', 'row between');
      top.appendChild(el('div', 'item-title', j.title));
      top.appendChild(el('span', 'pill', j.status));
      box.appendChild(top);

      if (j.progressPct != null) {
        const bar = el('div', 'progress-bar');
        const fill = el('div', 'progress-fill');
        fill.style.width = `${Math.max(0, Math.min(100, j.progressPct))}%`;
        bar.appendChild(fill);
        box.appendChild(bar);
      }
      const subText = dlSubText(j);
      const subEl = el('div', 'item-sub', subText);
      subEl.title = subText;
      if (j.error || j.status === 'waiting' || j.status === 'confirm') {
        subEl.style.whiteSpace = 'normal';
        subEl.style.wordBreak = 'break-word';
      }
      box.appendChild(subEl);

      const row = el('div', 'row');
      const btn = (label, cls, cmd) => {
        const b = el('button', `btn ${cls}btn-sm`, label);
        b.onclick = () => invoke(cmd, { jobId: j.id }).catch(showMediaErr);
        row.appendChild(b);
      };
      if (j.isFile && j.status === 'downloading') btn('Pause', '', 'pause_download');
      if (j.status === 'confirm') btn('Show Warning', 'btn-cyan ', 'confirm_download');
      if (j.isFile && j.canResume) btn('Resume', 'btn-cyan ', 'resume_download');
      if (j.status === 'downloading' || j.status === 'muxing' || j.status === 'waiting' || j.status === 'paused' || j.status === 'confirm') {
        if (j.isLive && (j.status === 'downloading' || j.status === 'waiting')) {
          const stopBtn = el('button', 'btn btn-cyan btn-sm', j.status === 'waiting' ? 'Stop waiting' : 'Stop & Save');
          stopBtn.onclick = () => invoke('stop_and_save_download', { jobId: j.id }).catch(showMediaErr);
          row.appendChild(stopBtn);
        }
        const cBtn = el('button', 'btn btn-danger btn-sm', 'Cancel');
        cBtn.title = j.isLive ? 'Stops and deletes the part being recorded (saved parts are kept)' : '';
        cBtn.onclick = () => invoke('cancel_download', { jobId: j.id });
        row.appendChild(cBtn);
      } else if (j.status === 'completed' || !j.isFile) {
        if (j.status === 'completed') btn('Open', 'btn-cyan ', 'open_downloaded_file');
        const fBtn = el('button', 'btn btn-sm', 'Show in Folder');
        fBtn.onclick = () => invoke('open_download_folder', { jobId: j.id });
        row.appendChild(fBtn);
      }
      if (row.childElementCount) box.appendChild(row);
      dlEl.appendChild(box);
    }
  }

  $('dlOpenFolderBtn').onclick = () => invoke('open_download_folder', { jobId: null });
  $('dlClearBtn').onclick = () => invoke('clear_finished_downloads');
  $('btnInstallYtdlp').onclick = async () => {
    const btn = $('btnInstallYtdlp');
    const errEl = $('ytdlpInstallErr');
    errEl.classList.add('hidden');
    btn.disabled = true;
    btn.textContent = 'Installing…';
    try {
      await invoke('install_ytdlp');
      await refreshMediaAndDownloads();
    } catch (e) {
      errEl.textContent = String(e);
      errEl.classList.remove('hidden');
    } finally {
      btn.disabled = false;
      btn.textContent = 'Install yt-dlp';
    }
  };
  $('dlScanBtn').onclick = () => scanActiveFormats(true);
  $('dlPickBtn').onclick = () => pickOnPage().catch(showMediaErr);
  $('dlYtdlpBtn').onclick = () => {
    showMediaErr('');
    const act = activeTab();
    if (!act || !act.url.startsWith('http')) {
      showMediaErr('Open a web page first.');
      return;
    }
    invoke('download_with_ytdlp', { tabId: act.id, url: act.url, title: act.title, formatSelector: null, audioOnly: false }).catch(showMediaErr);
  };

  // ---------------- Shield ----------------
  async function refreshShield() {
    adblockStats = await invoke('adblock_get_stats');
    browserConfig = await invoke('get_browser_config');
    $('abGlobalToggle').checked = adblockStats.enabled;
    $('pbGlobalToggle').checked = adblockStats.popupBlockerEnabled;
    $('skipLockersToggle').checked = browserConfig.skipLinkLockers !== false;
    $('rentryTabsToggle').checked = browserConfig.rentryNoNewTabs !== false;
    $('abStatsMeta').textContent = `${adblockStats.listCount} lists · ${adblockStats.totalBlockedAds} ads & ${adblockStats.totalBlockedPopups} popups blocked`;

    const host = activeHost();
    $('shieldSiteHost').textContent = host ? `Site: ${host}` : 'Internal Page';
    $('shieldToggleAdsBtn').disabled = !host;
    $('shieldTogglePopupsBtn').disabled = !host;
    if (host && browserConfig) {
      const adAllowed = (browserConfig.adblockAllowlist || []).some((h) => h.toLowerCase() === host);
      const popAllowed = (browserConfig.popupAllowlist || []).some((h) => h.toLowerCase() === host);
      $('shieldToggleAdsBtn').textContent = adAllowed ? 'Enable Adblock on Site' : 'Allow Ads on Site';
      $('shieldTogglePopupsBtn').textContent = popAllowed ? 'Block Popups on Site' : 'Allow Popups on Site';
    }

    const popEl = $('blockedPopupsList');
    popEl.innerHTML = '';
    const act = activeTab();
    const popups = (act && act.recentBlockedPopups) || [];
    if (!popups.length) {
      popEl.appendChild(el('p', 'muted small', 'No popups blocked on this tab.'));
    } else {
      for (const p of popups) {
        const box = el('div', 'item-box');
        box.appendChild(el('div', 'item-sub', p.url));
        const openBtn = el('button', 'btn btn-cyan btn-sm', 'Open Blocked Popup');
        openBtn.onclick = () => invoke('popup_open_blocked', { url: p.url, groupId: act.groupId || null });
        box.appendChild(openBtn);
        popEl.appendChild(box);
      }
    }
  }

  $('abGlobalToggle').onchange = (e) => invoke('adblock_toggle_global', { enabled: e.target.checked }).then(refreshShield);
  $('skipLockersToggle').onchange = (e) => invoke('set_browser_config', { patch: { skipLinkLockers: e.target.checked } }).then(refreshShield);
  $('rentryTabsToggle').onchange = (e) => invoke('set_browser_config', { patch: { rentryNoNewTabs: e.target.checked } }).then(refreshShield);
  $('pbGlobalToggle').onchange = (e) => invoke('popup_toggle_global', { enabled: e.target.checked }).then(refreshShield);
  $('abUpdateBtn').onclick = async () => {
    $('abUpdateBtn').disabled = true;
    $('abUpdateBtn').textContent = 'Updating…';
    try {
      await invoke('adblock_update_lists');
      await refreshShield();
    } catch (e) {
      alert(String(e));
    } finally {
      $('abUpdateBtn').disabled = false;
      $('abUpdateBtn').textContent = 'Update Lists';
    }
  };
  $('shieldToggleAdsBtn').onclick = async () => {
    const host = activeHost();
    if (host) await invoke('adblock_toggle_site', { host });
    await refreshShield();
  };
  $('shieldTogglePopupsBtn').onclick = async () => {
    const host = activeHost();
    if (host) await invoke('popup_allow_site', { host });
    await refreshShield();
  };

  // ---------------- Settings & Extensions ----------------
  function renderIntegrationSettings() {
    const c = browserConfig || {};
    const homeOn = homeConnected();
    const tpOn = tabpaladinConnected();

    $('cfgHomeAuthBox').classList.toggle('hidden', homeOn);
    $('cfgHomeConnectedBox').classList.toggle('hidden', !homeOn);
    if (homeOn) {
      const uname = (browserState && browserState.homeUsername) || c.homeUsername || 'Signed in';
      $('cfgHomeUserLabel').textContent = `Signed in as ${uname}`;
      $('cfgHomeLocalConnected').value = c.homeLocalUrl || '';
      $('cfgHomeHttpsConnected').value = c.homeHttpsUrl || '';
    } else {
      $('cfgHomeLocal').value = c.homeLocalUrl || '';
      $('cfgHomeHttps').value = c.homeHttpsUrl || '';
    }

    const builtin = Boolean(c.tabpaladinBuiltin);
    // The edition for everyone has no Home and no TabPaladin server.
    const pub = Boolean(browserState && browserState.publicEdition);
    $('cfgHomeCard').classList.toggle('hidden', pub);
    $('cfgTpBuiltinRow').classList.toggle('hidden', pub);
    $('cfgTpBuiltin').checked = builtin;
    $('cfgTpBuiltinNote').classList.toggle('hidden', !builtin);
    // On this computer there is no account, no address and nothing to sign out of.
    $('cfgTpAuthBox').classList.toggle('hidden', tpOn || builtin);
    $('cfgTpConnectedBox').classList.toggle('hidden', !tpOn);
    $('cfgTpLogoutBtn').classList.toggle('hidden', builtin);
    $('cfgTpLocalConnected').closest('label').classList.toggle('hidden', builtin);
    $('cfgTpHttpsConnected').closest('label').classList.toggle('hidden', builtin);
    $('cfgTpAutoClose').closest('label').classList.toggle('hidden', builtin);
    if (tpOn) {
      const tpUser = builtin ? 'On this computer' : (tpSnap && tpSnap.username) ? `@${tpSnap.username}` : 'Connected';
      $('cfgTpUserLabel').textContent = tpUser;
      const wfCount = (tpSnap && tpSnap.workflows && tpSnap.workflows.length) || 0;
      const bmCount = (tpSnap && tpSnap.bookmarks && tpSnap.bookmarks.length) || 0;
      $('cfgTpConnectedMeta').textContent = tpSnap && tpSnap.lastSynced
        ? `${wfCount} workflows · ${bmCount} bookmarks · synced ${tpSnap.lastSynced}`
        : 'Connected';
      $('cfgTpLocalConnected').value = c.tabpaladinLocalUrl || '';
      $('cfgTpHttpsConnected').value = c.tabpaladinHttpsUrl || '';
    } else {
      $('cfgTpLocal').value = c.tabpaladinLocalUrl || '';
      $('cfgTpHttps').value = c.tabpaladinHttpsUrl || '';
      $('cfgTpHomeBtn').classList.toggle('hidden', !homeOn);
    }
  }

  // The list shows the engine when it is one of the known ones; any other
  // address is "Another one", with the address field to type it in.
  function syncSearchPreset() {
    const sel = $('cfgSearchPreset');
    const cur = $('cfgSearchEngine').value.trim();
    const known = Array.from(sel.options).some((o) => o.value && o.value === cur);
    sel.value = known ? cur : '';
    $('cfgSearchEngineRow').classList.toggle('hidden', known);
    $('cfgSearchNote').textContent = browserState && browserState.publicEdition
      ? 'Used for what you type in the address bar, and shown in a new tab.'
      : 'Used for what you type in the address bar.';
  }
  $('cfgSearchPreset').onchange = () => {
    const v = $('cfgSearchPreset').value;
    if (v) $('cfgSearchEngine').value = v;
    $('cfgSearchEngineRow').classList.toggle('hidden', Boolean(v));
    if (!v) $('cfgSearchEngine').focus();
  };

  async function refreshSettings() {
    browserConfig = await invoke('get_browser_config');
    const c = browserConfig;
    $('cfgTpAutoClose').checked = Boolean(c.tabpaladinAutoSyncCloses);
    $('cfgIdleMinutes').value = String(c.idleUnloadMinutes ?? 10);
    $('cfgAutoPause').checked = c.autoPauseBackground !== false;
    $('cfgIdlePauseMinutes').value = String(c.idlePauseMinutes ?? 30);
    $('cfgBwLockMinutes').value = String(c.bitwardenAutoLockMinutes ?? 15);
    $('cfgDownloadDir').value = c.downloadDir || '';
    $('cfgYtdlpPath').value = c.ytdlpPath || '';
    $('cfgSearchEngine').value = c.searchEngine || '';
    syncSearchPreset();
    renderIntegrationSettings();

    try {
      const exts = await invoke('list_extensions');
      const extEl = $('extList');
      extEl.innerHTML = '';
      if (!exts.length) {
        extEl.appendChild(el('p', 'muted small', 'No sideloaded MV3 extensions yet.'));
      } else {
        for (const ex of exts) {
          const box = el('div', 'item-box');
          box.appendChild(el('div', 'item-title', ex.name || ex.id));
          box.appendChild(el('div', 'item-sub', `${ex.id} · ${ex.enabled ? 'Enabled' : 'Disabled'}`));
          extEl.appendChild(box);
        }
      }
    } catch (_) {}
  }

  $('cfgSaveBtn').onclick = async () => {
    try {
      const homeLocal = homeConnected() ? $('cfgHomeLocalConnected').value.trim() : $('cfgHomeLocal').value.trim();
      const homeHttps = homeConnected() ? $('cfgHomeHttpsConnected').value.trim() : $('cfgHomeHttps').value.trim();
      const tpLocal = tabpaladinConnected() ? $('cfgTpLocalConnected').value.trim() : $('cfgTpLocal').value.trim();
      const tpHttps = tabpaladinConnected() ? $('cfgTpHttpsConnected').value.trim() : $('cfgTpHttps').value.trim();
      browserConfig = await invoke('set_browser_config', {
        patch: {
          homeLocalUrl: homeLocal,
          homeHttpsUrl: homeHttps,
          tabpaladinLocalUrl: tpLocal,
          tabpaladinHttpsUrl: tpHttps,
          tabpaladinAutoSyncCloses: $('cfgTpAutoClose').checked,
          idleUnloadMinutes: Number($('cfgIdleMinutes').value) || 0,
          autoPauseBackground: $('cfgAutoPause').checked,
          idlePauseMinutes: Number($('cfgIdlePauseMinutes').value) || 0,
          bitwardenAutoLockMinutes: Number($('cfgBwLockMinutes').value) || 0,
          downloadDir: $('cfgDownloadDir').value.trim(),
          ytdlpPath: $('cfgYtdlpPath').value.trim(),
          searchEngine: $('cfgSearchEngine').value.trim(),
        },
      });
      renderIntegrationSettings();
      $('cfgSavedMsg').classList.remove('hidden');
      setTimeout(() => $('cfgSavedMsg').classList.add('hidden'), 2000);
    } catch (e) {
      alert(String(e));
    }
  };

  $('cfgHomeLoginBtn').onclick = async () => {
    try {
      $('cfgHomeErr').classList.add('hidden');
      $('cfgHomeLoginBtn').disabled = true;
      browserConfig = await invoke('home_login', {
        localUrl: $('cfgHomeLocal').value.trim(),
        httpsUrl: $('cfgHomeHttps').value.trim(),
        username: $('cfgHomeUser').value.trim(),
        password: $('cfgHomePass').value,
      });
      $('cfgHomePass').value = '';
      browserState = await invoke('get_browser_state');
      tpSnap = await invoke('tabpaladin_status');
      syncIntegrationVisibility();
      renderIntegrationSettings();
      if (currentPanel === 'apps') renderApps();
      if (currentPanel === 'tabpaladin') renderTabPaladin();
    } catch (e) {
      $('cfgHomeErr').textContent = String(e);
      $('cfgHomeErr').classList.remove('hidden');
    } finally {
      $('cfgHomeLoginBtn').disabled = false;
    }
  };

  $('cfgHomeLogoutBtn').onclick = async () => {
    try {
      browserConfig = await invoke('home_logout');
      browserState = await invoke('get_browser_state');
      syncIntegrationVisibility();
      renderIntegrationSettings();
    } catch (e) {
      alert(String(e));
    }
  };

  $('cfgHomeOpenBtn').onclick = () => invoke('go_home').catch(alert);

  $('cfgTpHomeBtn').onclick = async () => {
    try {
      $('cfgTpErr').classList.add('hidden');
      $('cfgTpHomeBtn').disabled = true;
      tpSnap = await invoke('tabpaladin_connect_via_home', {
        localUrl: $('cfgTpLocal').value.trim(),
        httpsUrl: $('cfgTpHttps').value.trim(),
      });
      browserConfig = await invoke('get_browser_config');
      browserState = await invoke('get_browser_state');
      syncIntegrationVisibility();
      renderIntegrationSettings();
    } catch (e) {
      $('cfgTpErr').textContent = String(e);
      $('cfgTpErr').classList.remove('hidden');
    } finally {
      $('cfgTpHomeBtn').disabled = false;
    }
  };

  $('cfgTpLoginBtn').onclick = async () => {
    try {
      $('cfgTpErr').classList.add('hidden');
      $('cfgTpLoginBtn').disabled = true;
      tpSnap = await invoke('tabpaladin_login', {
        username: $('cfgTpUser').value.trim(),
        password: $('cfgTpPass').value,
        localUrl: $('cfgTpLocal').value.trim(),
        httpsUrl: $('cfgTpHttps').value.trim(),
      });
      $('cfgTpPass').value = '';
      browserConfig = await invoke('get_browser_config');
      browserState = await invoke('get_browser_state');
      syncIntegrationVisibility();
      renderIntegrationSettings();
    } catch (e) {
      $('cfgTpErr').textContent = String(e);
      $('cfgTpErr').classList.remove('hidden');
    } finally {
      $('cfgTpLoginBtn').disabled = false;
    }
  };

  $('cfgTpTokenBtn').onclick = async () => {
    try {
      $('cfgTpErr').classList.add('hidden');
      $('cfgTpTokenBtn').disabled = true;
      tpSnap = await invoke('tabpaladin_set_token', {
        token: $('cfgTpToken').value.trim(),
        localUrl: $('cfgTpLocal').value.trim(),
        httpsUrl: $('cfgTpHttps').value.trim(),
      });
      $('cfgTpToken').value = '';
      browserConfig = await invoke('get_browser_config');
      browserState = await invoke('get_browser_state');
      syncIntegrationVisibility();
      renderIntegrationSettings();
    } catch (e) {
      $('cfgTpErr').textContent = String(e);
      $('cfgTpErr').classList.remove('hidden');
    } finally {
      $('cfgTpTokenBtn').disabled = false;
    }
  };

  $('cfgTpSyncBtn').onclick = async () => {
    try {
      tpSnap = await invoke('tabpaladin_sync');
      renderIntegrationSettings();
    } catch (e) {
      alert(String(e));
    }
  };

  $('cfgTpBuiltin').onchange = async (e) => {
    const on = e.target.checked;
    const open = ((browserState && browserState.groups) || []).filter((g) => g.workflowId).length;
    if (open && !confirm(`${open} open workflow${open === 1 ? '' : 's'} will stay open as ordinary groups, no longer linked to TabPaladin. Go on?`)) {
      e.target.checked = !on;
      return;
    }
    $('cfgTpBuiltinErr').classList.add('hidden');
    try {
      tpSnap = await invoke('tabpaladin_set_builtin', { on });
    } catch (err) {
      $('cfgTpBuiltinErr').textContent = String(err);
      $('cfgTpBuiltinErr').classList.remove('hidden');
    }
    browserConfig = await invoke('get_browser_config');
    browserState = await invoke('get_browser_state');
    syncIntegrationVisibility();
    renderIntegrationSettings();
  };

  $('cfgTpLogoutBtn').onclick = async () => {
    try {
      tpSnap = await invoke('tabpaladin_disconnect');
      browserConfig = await invoke('get_browser_config');
      browserState = await invoke('get_browser_state');
      syncIntegrationVisibility();
      renderIntegrationSettings();
    } catch (e) {
      alert(String(e));
    }
  };

  $('extLoadBtn').onclick = async () => {
    try {
      $('extErr').classList.add('hidden');
      await invoke('load_unpacked_extension', { folderPath: $('extPathInput').value.trim() });
      $('extPathInput').value = '';
      await refreshSettings();
    } catch (e) {
      $('extErr').textContent = String(e);
      $('extErr').classList.remove('hidden');
    }
  };

  // ---------------- Event Subscriptions ----------------
  listen('browser:state', (evt) => {
    const prevTabId = activeTab() && activeTab().id;
    const prevUrl = activeTab() && activeTab().url;
    const prevHome = browserState && browserState.homeConnected;
    const prevTp = browserState && browserState.tabpaladinConnected;
    const wasOpen = browserState && browserState.sidebarOpen;
    browserState = evt.payload;
    const moved = prevTabId !== (activeTab() && activeTab().id) || prevUrl !== (activeTab() && activeTab().url);
    if (moved) {
      // Another page: what was on screen and what was picked there no longer apply.
      picked = null;
      pageVideos = [];
      adsOpen = false;
    } else if (!wasOpen && browserState.sidebarOpen && currentPanel === 'media' && !picking) {
      followPage();
    }
    if (browserConfig && browserState && browserState.mode) {
      browserConfig.mode = browserState.mode;
    }
    if (browserState && (browserState.homeConnected !== prevHome || browserState.tabpaladinConnected !== prevTp)) {
      invoke('get_browser_config').then((cfg) => {
        browserConfig = cfg;
        if (currentPanel === 'settings') renderIntegrationSettings();
        if (currentPanel === 'apps') renderApps();
      }).catch(() => {});
    }
    syncIntegrationVisibility();
    syncRailAndMode();
    if (browserState && browserState.sidebarPanel && browserState.sidebarPanel !== currentPanel) {
      setPanel(browserState.sidebarPanel);
      return;
    }
    if (currentPanel === 'tabpaladin') renderTabPaladin();
    if (currentPanel === 'apps') renderApps();
    if (currentPanel === 'settings') renderIntegrationSettings();
    if (currentPanel === 'shield') refreshShield();
    if (currentPanel === 'bitwarden' && (prevTabId !== (activeTab() && activeTab().id) || prevUrl !== (activeTab() && activeTab().url))) {
      refreshBitwarden();
    }
    if (currentPanel === 'media' && (prevTabId !== (activeTab() && activeTab().id) || prevUrl !== (activeTab() && activeTab().url))) {
      refreshMediaAndDownloads();
    }
  });

  listen('tabpaladin:updated', (evt) => {
    tpSnap = evt.payload;
    if (currentPanel === 'tabpaladin') renderTabPaladin();
    if (currentPanel === 'settings') renderIntegrationSettings();
  });

  listen('bitwarden:updated', () => {
    if (currentPanel === 'bitwarden') refreshBitwarden();
  });

  listen('media:updated', (evt) => {
    const act = activeTab();
    if (act && evt.payload && evt.payload.tabId === act.id) {
      tabMedia = evt.payload.items || [];
      if (currentPanel === 'media') renderMedia();
    }
  });

  listen('downloads:updated', (evt) => {
    downloadJobs = evt.payload || [];
    if (currentPanel === 'media') renderDownloads();
  });

  Promise.all([
    invoke('get_browser_state'),
    invoke('get_browser_config'),
    invoke('tabpaladin_status'),
  ]).then(([st, cfg, tp]) => {
    browserState = st;
    browserConfig = cfg;
    tpSnap = tp;
    syncIntegrationVisibility();
    setPanel(st.sidebarPanel || 'bitwarden');
  });
})();
