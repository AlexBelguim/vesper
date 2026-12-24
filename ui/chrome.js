(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen, emit } = window.__TAURI__.event;

  let browserState = null;
  let mediaCounts = {};
  let bwMatchCount = 0;
  let activeDlCount = 0;
  let dlDoneUnseen = false; // something finished since the list was last opened

  // Split layouts a group can show its tabs in.
  const LAYOUTS = {
    cols2: { name: 'Side by side', glyph: '◫', sub: 'Two tabs next to each other' },
    rows2: { name: 'Top and bottom', glyph: '⊟', sub: 'Two tabs above each other' },
    'main-side': { name: 'One big, two small', glyph: '⊢', sub: 'One large tab, two stacked beside it' },
    grid4: { name: '2 × 2 grid', glyph: '⊞', sub: 'Four tabs in a grid' },
  };
  const LAYOUT_ORDER = ['cols2', 'rows2', 'main-side', 'grid4'];
  // Tabs in a group's split view (a tree of panes), in order.
  function viewIds(group) {
    const out = [];
    const walk = (n) => {
      if (!n) return;
      if (n.kind === 'leaf') {
        if (n.tabId) out.push(n.tabId);
        for (const id of n.stack || []) out.push(id);
      } else {
        for (const c of n.children || [n.a, n.b]) walk(c);
      }
    };
    walk(group && group.view);
    return out;
  }
  function viewOfTab(tab) {
    if (!tab || !tab.groupId || !browserState) return null;
    const g = (browserState.groups || []).find((x) => x.id === tab.groupId);
    return g && viewIds(g).includes(tab.id) ? g : null;
  }

  // Site stacks: per view (general or a workflow), the sites whose tabs are
  // folded into one pill. '*' folds every site.
  const STACK_KEY = 'vesper.siteStacks';
  let siteStacks = {};
  try {
    siteStacks = JSON.parse(localStorage.getItem(STACK_KEY) || '{}') || {};
  } catch (_) {
    siteStacks = {};
  }
  const hostOf = (url) => {
    try {
      const u = new URL(url);
      return /^https?:$/.test(u.protocol) ? u.hostname.replace(/^www\./, '') : '';
    } catch (_) {
      return '';
    }
  };
  const stackScope = () => (browserState && browserState.activeWorkflowGroupId) || 'general';
  // Sites are grouped by default: every site with two or more tabs is one
  // chip. Kept here: what the user took out of that (whole sites per view,
  // single tabs), and whether grouping is switched off for a view.
  const LOOSE_KEY = 'vesper.siteLoose';
  let looseCfg = { off: {}, hosts: {}, tabs: [] };
  try {
    const saved = JSON.parse(localStorage.getItem(LOOSE_KEY) || 'null');
    if (saved) looseCfg = { off: saved.off || {}, hosts: saved.hosts || {}, tabs: saved.tabs || [] };
    else if (siteStacks && Object.keys(siteStacks).length === 0) looseCfg = { off: {}, hosts: {}, tabs: [] };
  } catch (_) {}
  const saveLoose = () => {
    try {
      localStorage.setItem(LOOSE_KEY, JSON.stringify(looseCfg));
    } catch (_) {}
    render();
  };
  const groupingOff = () => Boolean(looseCfg.off[stackScope()]);
  const setGroupingOff = (on) => {
    looseCfg.off[stackScope()] = on;
    saveLoose();
  };
  const hostLoose = (host) => (looseCfg.hosts[stackScope()] || []).includes(host);
  const setHostLoose = (host, on) => {
    const set = new Set(looseCfg.hosts[stackScope()] || []);
    if (on) set.add(host);
    else set.delete(host);
    looseCfg.hosts[stackScope()] = Array.from(set);
    if (!on && browserState) {
      // Grouping a site again also takes back its pulled-out tabs.
      const ids = new Set(browserState.tabs.filter((t) => hostOf(t.url) === host).map((t) => t.id));
      looseCfg.tabs = looseCfg.tabs.filter((id) => !ids.has(id));
    }
    saveLoose();
  };
  const tabLoose = (id) => looseCfg.tabs.includes(id);
  const setTabLoose = (id, on) => {
    const live = new Set(((browserState && browserState.tabs) || []).map((t) => t.id));
    const set = new Set(looseCfg.tabs.filter((x) => live.has(x)));
    if (on) set.add(id);
    else set.delete(id);
    looseCfg.tabs = Array.from(set);
    saveLoose();
  };

  // Toolbar button, only while a split view is on screen: borders thick or thin.
  let splitThin = false;
  invoke('get_split_info').then((i) => { splitThin = Boolean(i && i.thin); }).catch(() => {});
  function updateSplitBtn() {
    const btn = $('btnSplitBorders');
    if (!btn) return;
    btn.classList.toggle('hidden', !viewOfTab(activeTab()));
    btn.classList.toggle('active', !splitThin);
    btn.title = splitThin ? 'Split view: show the borders (to drag them)' : 'Split view: make the borders hairlines';
    btn.onclick = () =>
      invoke('toggle_split_borders')
        .then((thin) => {
          splitThin = Boolean(thin);
          updateSplitBtn();
        })
        .catch(console.error);
  }

  // One native menu at the mouse for tabs, groups and site chips.
  // entries: { label, fn } | { label, items: [...] } | 'sep' | null (skipped)
  let menuActions = new Map();
  function openMenu(entries) {
    menuActions = new Map();
    let n = 0;
    const conv = (list) => {
      const out = [];
      for (const e of list) {
        if (!e) continue;
        if (e === 'sep') {
          if (out.length && out[out.length - 1] !== 'sep') out.push('sep');
        } else if (e.items) {
          const kids = conv(e.items);
          if (kids.length) out.push({ label: e.label, items: kids });
        } else {
          const id = `ctx:${++n}`;
          menuActions.set(id, e.fn);
          out.push({ id, label: e.label });
        }
      }
      while (out.length && out[out.length - 1] === 'sep') out.pop();
      return out;
    };
    invoke('hide_workflow_popover').catch(() => {});
    invoke('show_context_menu', { items: conv(entries) }).catch(console.error);
  }
  // The hover list of a site chip asks for these.
  listen('stack:action', (evt) => {
    const p = evt.payload || {};
    if (p.action === 'loose-tab' && p.tabId) setTabLoose(p.tabId, true);
    else if (p.action === 'loose-host' && p.host) setHostLoose(p.host, true);
  }).catch(() => {});
  listen('ctx-menu:choice', async (evt) => {
    const fn = menuActions.get(evt.payload);
    if (!fn) return;
    try {
      await fn();
    } catch (e) {
      console.error(e);
      alert(String(e));
    }
  }).catch(() => {});

  let dragState = null;
  let middleDownTarget = null;
  let deferredRender = false;
  let suppressClickUntil = 0;
  let hoverPopoverTimer = null;
  let lastRenderedActiveTabId = null;

  const $ = (id) => document.getElementById(id);

  window.__focusOmnibox = function () {
    const inp = $('omniboxInput');
    if (inp) {
      inp.focus();
      inp.select();
    }
  };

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

  let contextFor = null;
  function dismissContext() {
    $('contextOverlay').classList.add('hidden');
    contextFor = null;
  }
  // A second right-click on the same thing closes its option bar again.
  function toggledOff(key) {
    if (contextFor === key && !$('contextOverlay').classList.contains('hidden')) {
      dismissContext();
      return true;
    }
    contextFor = key;
    return false;
  }

  function clearHoverTimer() {
    if (hoverPopoverTimer) {
      clearTimeout(hoverPopoverTimer);
      hoverPopoverTimer = null;
    }
  }

  function showTabContext(tab) {
    dismissContext();
    const groups = (browserState && browserState.groups) || [];
    const host = hostOf(tab.url);
    const active = activeTab();
    const activeGroup = active && active.groupId ? groups.find((g) => g.id === active.groupId) : null;
    const canSplit = active && active.id !== tab.id && activeGroup && !activeGroup.workflowId && !tab.pinned && !active.pinned;
    const snap = (side) => () => invoke('split_drop', { tabId: tab.id, targetTabId: active.id, side });
    openMenu([
      {
        label: tab.sleeping ? 'Wake' : 'Unload (free memory)',
        fn: () => (tab.sleeping ? invoke('activate_tab', { tabId: tab.id }) : invoke('unload_tab', { tabId: tab.id })),
      },
      { label: 'Copy address', fn: () => invoke('copy_text', { text: tab.url }) },
      { label: tab.mobile ? 'Show the desktop page' : 'Show the mobile page', fn: () => invoke('set_tab_mobile', { tabId: tab.id }) },
      { label: 'Reload', fn: () => invoke('reload_tab', { tabId: tab.id }) },
      { label: 'Duplicate', fn: () => invoke('duplicate_tab', { tabId: tab.id }) },
      { label: tab.pinned ? 'Stop keeping it playing' : 'Keep playing', fn: () => invoke('pin_tab', { tabId: tab.id }) },
      'sep',
      viewOfTab(tab) && { label: 'Take out of split view', fn: () => invoke('view_remove', { tabId: tab.id }) },
      viewOfTab(tab) && { label: 'Make standalone', fn: () => invoke('view_remove', { tabId: tab.id, ungroup: true }) },
      canSplit && {
        label: 'Split with the tab in view',
        items: [
          { label: 'On the left', fn: snap('left') },
          { label: 'On the right', fn: snap('right') },
          { label: 'On top', fn: snap('top') },
          { label: 'At the bottom', fn: snap('bottom') },
        ],
      },
      {
        label: 'Add to group',
        items: [
          ...groups
            .filter((g) => g.id !== tab.groupId)
            .slice(0, 12)
            .map((g) => ({
              label: g.title,
              fn: () => invoke('reorder_tab', { tabId: tab.id, targetTabId: null, insertAfter: true, targetGroupId: g.id }),
            })),
          'sep',
          {
            label: 'New group',
            fn: () => invoke('create_group', { title: `Group ${groups.length + 1}`, color: null, tabIds: [tab.id] }),
          },
        ],
      },
      tab.groupId && {
        label: 'Move out of the group',
        fn: () => invoke('pull_tab_out_of_workflow', { tabId: tab.id, activate: true, exitView: false }),
      },
      'sep',
      host && tabLoose(tab.id) && { label: `Back into the ${host} chip`, fn: () => setTabLoose(tab.id, false) },
      host && hostLoose(host) && { label: `Group ${host} tabs again`, fn: () => setHostLoose(host, false) },
      !groupingOff() && ((looseCfg.hosts[stackScope()] || []).length || looseCfg.tabs.length) && {
        label: 'Group all sites again',
        fn: () => {
          looseCfg.hosts[stackScope()] = [];
          looseCfg.tabs = [];
          saveLoose();
        },
      },
      {
        label: groupingOff() ? 'Group tabs by site' : 'Stop grouping tabs by site',
        fn: () => setGroupingOff(!groupingOff()),
      },
      'sep',
      { label: 'Open in new window', fn: () => invoke('detach_tab_to_window', { tabId: tab.id, screenX: null, screenY: null }) },
      browserState && browserState.tabpaladinConnected && {
        label: 'Bookmark to TabPaladin',
        fn: () => invoke('tabpaladin_save_tab_bookmark', { tabId: tab.id }),
      },
      'sep',
      { label: 'Close tab', fn: () => invoke('close_tab', { tabId: tab.id }) },
    ]);
  }

  async function showGroupContext(group) {
    dismissContext();
    const saved = group.workflowId ? [] : await invoke('list_layouts').catch(() => []);
    const inThisWf = browserState && browserState.activeWorkflowGroupId === group.id;
    const plain = !group.workflowId;
    const tp = browserState && browserState.tabpaladinConnected;
    openMenu([
      plain && !inThisWf && {
        label: group.collapsed ? 'Unfold' : 'Fold',
        fn: () => invoke('toggle_group_collapse', { groupId: group.id }),
      },
      {
        label: inThisWf ? 'Back to normal view' : plain ? 'Show only this group' : 'Enter workflow view',
        fn: () => (inThisWf ? invoke('exit_workflow_view') : invoke('enter_workflow_view', { groupId: group.id })),
      },
      { label: plain ? 'New tab in group' : 'New tab in workflow', fn: () => invoke('create_tab', { url: null, groupId: group.id, lazy: false }) },
      'sep',
      plain && {
        label: 'Arrange as',
        items: LAYOUT_ORDER.map((key) => ({
          label: LAYOUTS[key].name,
          fn: () => invoke('set_group_layout', { groupId: group.id, layout: key }),
        })),
      },
      {
        label: 'Layouts',
        items: [
          ...saved.map((name) => ({ label: `Open "${name}"`, fn: () => invoke('apply_layout', { groupId: group.id, name }) })),
          'sep',
          group.view && {
            label: 'Save this layout…',
            fn: async () => {
              const name = prompt('Name for this layout:', `Layout ${saved.length + 1}`);
              if (name && name.trim()) await invoke('save_layout', { groupId: group.id, name: name.trim() });
            },
          },
          saved.length && {
            label: 'Remove a saved layout',
            items: saved.map((name) => ({ label: name, fn: () => invoke('save_layout', { groupId: null, name }) })),
          },
        ],
      },
      group.view && { label: 'Separate all', fn: () => invoke('view_remove', { groupId: group.id }) },
      'sep',
      { label: 'Unload group (free memory)', fn: () => invoke('unload_group', { groupId: group.id }) },
      tp && !plain && { label: 'Sync workflow to TabPaladin', fn: () => invoke('tabpaladin_update_workflow', { groupId: group.id }) },
      tp && plain && {
        label: 'Save as TabPaladin workflow',
        fn: () => invoke('tabpaladin_save_group_as_workflow', { title: group.title, groupId: group.id }),
      },
      'sep',
      { label: 'Close all tabs of this group', fn: () => invoke('close_group', { groupId: group.id }) },
    ]);
  }

  function updateScrollButtons() {
    const strip = $('tabStrip');
    if (!strip) return;
    const overflowing = strip.scrollWidth > strip.clientWidth + 2;
    $('btnTabScrollLeft').classList.toggle('hidden', !overflowing);
    $('btnTabScrollRight').classList.toggle('hidden', !overflowing);
  }

  function updateTabStripLayout() {
    const row = $('tabRow');
    const strip = $('tabStrip');
    if (!row || !strip) return;

    const brandW = $('btnBrand').offsetWidth || 24;
    const newTabW = $('btnNewTab').offsetWidth || 26;
    const actionsW = $('tabStripActions').offsetWidth || 72;
    const winW = document.querySelector('.win-controls') ? document.querySelector('.win-controls').offsetWidth : 122;
    const fixedW = $('tabFixed') ? $('tabFixed').offsetWidth : 0;
    const reserved = brandW + newTabW + actionsW + winW + fixedW + 96;
    const avail = Math.max(120, row.clientWidth - reserved);

    const pills = strip.querySelectorAll('.workflow-tab, .workflow-back-tab');
    let pillWidth = 0;
    for (const p of pills) {
      pillWidth += p.offsetWidth || 132;
    }

    const regularTabs = strip.querySelectorAll('.tab:not(.pinned)');
    const regCount = regularTabs.length;
    if (regCount > 0) {
      const perTabAvail = (avail - pillWidth) / regCount;
      const isCompact = strip.classList.contains('compact-icons');
      if (isCompact) {
        if (perTabAvail >= 84) strip.classList.remove('compact-icons');
      } else if (perTabAvail < 78) {
        strip.classList.add('compact-icons');
      }
    } else {
      strip.classList.remove('compact-icons');
    }

    updateScrollButtons();
  }

  function renderTabNode(tab) {
    const isActive = browserState.activeTabId === tab.id;
    const node = el('div', 'tab');
    node.dataset.kind = 'tab';
    node.dataset.tabId = tab.id;
    node.dataset.groupId = tab.groupId || '';
    if (isActive) node.classList.add('active');
    if (tab.sleeping) node.classList.add('sleeping');
    if (tab.pinned) node.classList.add('pinned');
    const stateNote = tab.sleeping
      ? '\n(Sleeping — 0 MB RAM)'
      : tab.pinned
        ? '\n(Keep playing: never paused or put to sleep)'
        : tab.autoPaused
          ? '\n(Paused and muted while in the background)'
          : '';
    node.title = `${tab.title}\n${tab.url}${stateNote}\nDrag to reorder, onto ▶ to keep it playing, or outside to open a window · Right-click for actions`;

    if (tab.favicon) {
      const img = el('img', 'tab-fav');
      img.src = tab.favicon;
      img.alt = '';
      img.draggable = false;
      node.appendChild(img);
    } else {
      const letter = (tab.title || tab.url || 'N').trim().charAt(0).toUpperCase() || 'N';
      node.appendChild(el('span', 'tab-fav-fallback', letter));
    }

    if (tab.mpvActive) {
      const mpvDot = el('span', 'tab-mpv');
      mpvDot.title = 'Native libmpv / HDR active';
      node.appendChild(mpvDot);
    }

    node.appendChild(el('span', 'tab-title', tab.title || 'New Tab'));

    if (tab.sleeping) {
      const sleepTag = el('span', 'tab-badge', '☾');
      sleepTag.title = 'Unloaded (0 MB RAM)';
      node.appendChild(sleepTag);
    } else if (tab.loading) {
      const loadTag = el('span', 'tab-badge', '⋯');
      node.appendChild(loadTag);
    } else if (tab.autoPaused) {
      const holdTag = el('span', 'tab-badge tab-held', '⏸');
      holdTag.title = 'Paused and muted while in the background';
      node.appendChild(holdTag);
    }

    const closeBtn = el('button', 'tab-close', '×');
    closeBtn.type = 'button';
    closeBtn.title = 'Close Tab';
    closeBtn.onclick = (e) => {
      e.stopPropagation();
      invoke('close_tab', { tabId: tab.id }).catch(console.error);
    };
    node.appendChild(closeBtn);

    node.addEventListener('pointerdown', (e) => {
      if (e.button !== 0 || e.target === closeBtn || closeBtn.contains(e.target)) return;
      dragState = {
        kind: 'tab',
        tabId: tab.id,
        groupId: tab.groupId || '',
        startX: e.clientX,
        startY: e.clientY,
        pointerId: e.pointerId,
        active: false,
        node,
        dropTarget: null,
      };
    });

    node.onclick = () => {
      if (Date.now() < suppressClickUntil) return;
      invoke('activate_tab', { tabId: tab.id }).catch(console.error);
    };
    node.addEventListener('mousedown', (e) => {
      if (e.button === 1) {
        e.preventDefault();
        e.stopPropagation();
        middleDownTarget = { kind: 'tab', id: tab.id };
      }
    });
    node.addEventListener('mouseup', (e) => {
      if (e.button === 1 && middleDownTarget && middleDownTarget.kind === 'tab' && middleDownTarget.id === tab.id) {
        middleDownTarget = null;
        e.preventDefault();
        e.stopPropagation();
        if (e.shiftKey) {
          // Shift+middle-click: fold this site's tabs back into their chip.
          const h = hostOf(tab.url);
          if (tabLoose(tab.id)) setTabLoose(tab.id, false);
          if (h && hostLoose(h)) setHostLoose(h, false);
          return;
        }
        invoke('close_tab', { tabId: tab.id }).catch(console.error);
      }
    });
    node.onauxclick = (e) => {
      if (e.button === 1) {
        e.preventDefault();
      }
    };
    node.oncontextmenu = (e) => {
      e.preventDefault();
      showTabContext(tab);
    };

    return node;
  }

  function renderWorkflowPill(group, groupTabs, tpOn) {
    const activeGt = groupTabs.find((t) => t.id === browserState.activeTabId) || null;
    const plain = !group.workflowId;
    const open = plain && !group.collapsed;
    const pill = el('div', 'workflow-tab');
    if (plain) pill.classList.add('group-chip');
    if (open) pill.classList.add('open');
    pill.dataset.kind = 'group';
    pill.dataset.groupId = group.id;
    pill.dataset.firstTabId = groupTabs[0] ? groupTabs[0].id : '';
    pill.dataset.lastTabId = groupTabs[groupTabs.length - 1] ? groupTabs[groupTabs.length - 1].id : '';
    pill.style.setProperty('--wf-color', group.color || '#38bdf8');
    if (activeGt && !open) pill.classList.add('active');

    // No tooltip: hovering opens the list of its tabs.
    pill.appendChild(el('span', 'group-dot'));
    if (activeGt && activeGt.favicon && !open) {
      const img = el('img', 'tab-fav');
      img.src = activeGt.favicon;
      img.alt = '';
      img.draggable = false;
      pill.appendChild(img);
    }

    const labelText = activeGt && !open ? `${group.title}: ${activeGt.title}` : group.title;
    pill.appendChild(el('span', 'workflow-tab-title', labelText));
    pill.appendChild(el('span', 'group-count', `${groupTabs.length}`));

    if (tpOn && group.workflowId && group.dirty) {
      const syncDot = el('span', 'tab-mpv');
      syncDot.title = 'Unsynced workflow changes';
      pill.appendChild(syncDot);
    }

    pill.addEventListener('mouseenter', () => {
      if (dragState && dragState.active) return;
      clearHoverTimer();
      hoverPopoverTimer = setTimeout(() => {
        if (dragState && dragState.active) return;
        const rect = pill.getBoundingClientRect();
        invoke('show_workflow_popover', {
          groupId: group.id,
          anchorX: rect.left,
          anchorY: rect.bottom + 2,
        }).catch((err) => {
          pill.title = `Hover list failed: ${err}`;
        });
      }, 110);
    });

    pill.addEventListener('mouseleave', () => {
      clearHoverTimer();
      invoke('workflow_popover_hover', { hovering: false }).catch(() => {});
    });

    pill.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      dragState = {
        kind: 'group',
        groupId: group.id,
        startX: e.clientX,
        startY: e.clientY,
        pointerId: e.pointerId,
        active: false,
        node: pill,
        dropTarget: null,
      };
    });

    pill.onclick = () => {
      if (Date.now() < suppressClickUntil) return;
      clearHoverTimer();
      if (plain) {
        invoke('hide_workflow_popover').catch(() => {});
        invoke('toggle_group_collapse', { groupId: group.id }).catch(console.error);
        return;
      }
      invoke('enter_workflow_view', { groupId: group.id }).catch(console.error);
    };

    pill.addEventListener('mousedown', (e) => {
      if (e.button === 1) {
        e.preventDefault();
        e.stopPropagation();
        clearHoverTimer();
        middleDownTarget = { kind: 'group', id: group.id };
      }
    });
    pill.addEventListener('mouseup', (e) => {
      if (e.button === 1 && middleDownTarget && middleDownTarget.kind === 'group' && middleDownTarget.id === group.id) {
        middleDownTarget = null;
        e.preventDefault();
        e.stopPropagation();
        clearHoverTimer();
        if (e.shiftKey) {
          // Shift+middle-click: unfold every site chip in this group, or
          // fold them all again when they are already unfolded.
          const counts = new Map();
          for (const t of groupTabs) {
            const h = hostOf(t.url);
            if (h) counts.set(h, (counts.get(h) || 0) + 1);
          }
          const hosts = Array.from(counts).filter(([, n]) => n > 1).map(([h]) => h);
          const unfold = hosts.some((h) => !hostLoose(h));
          for (const h of hosts) setHostLoose(h, unfold);
          return;
        }
        invoke('close_group', { groupId: group.id }).catch(console.error);
      }
    });
    pill.onauxclick = (e) => {
      if (e.button === 1) {
        e.preventDefault();
      }
    };

    pill.oncontextmenu = (e) => {
      e.preventDefault();
      clearHoverTimer();
      invoke('hide_workflow_popover').catch(() => {});
      showGroupContext(group);
    };

    return pill;
  }

  // Which sites fold into a stack in this view: host -> its tabs (2 or more).
  function buildStacks(tabs) {
    const byHost = new Map();
    if (groupingOff()) return byHost;
    for (const t of tabs) {
      const h = hostOf(t.url);
      if (!h || hostLoose(h) || tabLoose(t.id)) continue;
      if (!byHost.has(h)) byHost.set(h, []);
      byHost.get(h).push(t);
    }
    for (const [h, list] of byHost) {
      if (list.length < 2) byHost.delete(h);
    }
    return byHost;
  }

  // One pill for all tabs of a site; hovering lists them, last used first.
  function renderSiteStack(host, tabs) {
    const byRecent = tabs.slice().sort((a, b) => (b.lastActiveMs || 0) - (a.lastActiveMs || 0));
    const activeIn = tabs.find((t) => t.id === browserState.activeTabId) || null;
    const pill = el('div', 'workflow-tab site-stack');
    pill.dataset.kind = 'site-stack';
    pill.dataset.firstTabId = tabs[0].id;
    pill.dataset.lastTabId = tabs[tabs.length - 1].id;
    if (activeIn) pill.classList.add('active');
    // No tooltip: hovering opens the list of its tabs.

    const withIcon = activeIn && activeIn.favicon ? activeIn : tabs.find((t) => t.favicon);
    if (withIcon) {
      const img = el('img', 'tab-fav');
      img.src = withIcon.favicon;
      img.alt = '';
      img.draggable = false;
      pill.appendChild(img);
    } else {
      pill.appendChild(el('span', 'tab-fav-fallback', host.charAt(0).toUpperCase()));
    }
    pill.appendChild(el('span', 'workflow-tab-title', activeIn ? activeIn.title || host : host));
    pill.appendChild(el('span', 'group-count', `${tabs.length}`));

    pill.addEventListener('mouseenter', () => {
      if (dragState && dragState.active) return;
      clearHoverTimer();
      hoverPopoverTimer = setTimeout(() => {
        if (dragState && dragState.active) return;
        const rect = pill.getBoundingClientRect();
        invoke('show_workflow_popover', {
          groupId: null,
          tabIds: tabs.map((t) => t.id),
          title: host,
          anchorX: rect.left,
          anchorY: rect.bottom + 2,
        }).catch((err) => {
          pill.title = `Hover list failed: ${err}`;
        });
      }, 110);
    });
    pill.addEventListener('mouseleave', () => {
      clearHoverTimer();
      invoke('workflow_popover_hover', { hovering: false }).catch(() => {});
    });
    pill.onclick = () => {
      if (Date.now() < suppressClickUntil) return;
      clearHoverTimer();
      // Last used tab; when that one is already in view, the one before it.
      const next = byRecent.find((t) => t.id !== browserState.activeTabId) || byRecent[0];
      const target = activeIn ? next : byRecent[0];
      invoke('hide_workflow_popover').catch(() => {});
      invoke('activate_tab', { tabId: target.id }).catch(console.error);
    };
    // Drag the chip to move all its tabs at once: onto a group, onto
    // "New group", or to another place in the bar.
    pill.addEventListener('pointerdown', (e) => {
      if (e.button !== 0) return;
      dragState = {
        kind: 'site',
        host,
        tabIds: tabs.map((t) => t.id),
        tabId: tabs[0].id,
        groupId: tabs[0].groupId || '',
        startX: e.clientX,
        startY: e.clientY,
        pointerId: e.pointerId,
        active: false,
        node: pill,
        dropTarget: null,
      };
    });
    // Middle-click closes all its tabs; with Shift it unfolds into tabs.
    pill.addEventListener('mousedown', (e) => {
      if (e.button === 1) {
        e.preventDefault();
        e.stopPropagation();
        clearHoverTimer();
        middleDownTarget = { kind: 'site', id: host };
      }
    });
    pill.addEventListener('mouseup', (e) => {
      if (e.button === 1 && middleDownTarget && middleDownTarget.kind === 'site' && middleDownTarget.id === host) {
        middleDownTarget = null;
        e.preventDefault();
        e.stopPropagation();
        clearHoverTimer();
        invoke('hide_workflow_popover').catch(() => {});
        if (e.shiftKey) {
          setHostLoose(host, true);
          return;
        }
        (async () => {
          for (const t of tabs) await invoke('close_tab', { tabId: t.id });
        })().catch(console.error);
      }
    });
    pill.onauxclick = (e) => {
      if (e.button === 1) e.preventDefault();
    };
    const moveAllTo = async (groupId) => {
      for (const t of tabs) {
        await invoke('reorder_tab', { tabId: t.id, targetTabId: null, insertAfter: true, targetGroupId: groupId });
      }
    };
    pill.oncontextmenu = (e) => {
      e.preventDefault();
      clearHoverTimer();
      const plainGroups = ((browserState && browserState.groups) || []).filter((g) => !g.workflowId && g.id !== (tabs[0].groupId || ''));
      openMenu([
        {
          label: `Move all ${tabs.length} to group`,
          items: [
            ...plainGroups.slice(0, 12).map((g) => ({ label: g.title, fn: () => moveAllTo(g.id) })),
            'sep',
            {
              label: 'New group',
              fn: () => {
                const count = ((browserState && browserState.groups) || []).length + 1;
                return invoke('create_group', { title: host, color: null, tabIds: tabs.map((t) => t.id) });
              },
            },
          ],
        },
        tabs[0].groupId && { label: 'Take all out of the group', fn: () => moveAllTo('') },
        'sep',
        { label: `Show all ${tabs.length} as tabs`, fn: () => setHostLoose(host, true) },
        { label: 'Stop grouping tabs by site', fn: () => setGroupingOff(true) },
        'sep',
        {
          label: 'Unload all (free memory)',
          fn: async () => {
            for (const t of tabs) if (!t.sleeping) await invoke('unload_tab', { tabId: t.id });
          },
        },
        {
          label: `Close all ${tabs.length} tabs`,
          fn: async () => {
            for (const t of tabs) await invoke('close_tab', { tabId: t.id });
          },
        },
      ]);
    };
    return pill;
  }

  // The keep-playing zone: tabs here are never auto-paused or put to sleep.
  function renderKeepZone(tabs) {
    const zone = el('div', 'keep-zone');
    zone.dataset.kind = 'keep-zone';
    if (tabs.length === 0) zone.classList.add('empty');
    const label = el('span', 'keep-label', '▶');
    label.title = 'Keep playing: tabs here are never paused, muted or put to sleep. Drag a tab here.';
    zone.appendChild(label);
    for (const tab of tabs) zone.appendChild(renderTabNode(tab));
    return zone;
  }

  function render() {
    try {
      updateSplitBtn();
    } catch (_) {}
    if (!browserState) return;
    if (dragState && dragState.active) {
      deferredRender = true;
      return;
    }

    const homeOn = Boolean(browserState.homeConnected);
    const tpOn = Boolean(browserState.tabpaladinConnected);
    const groups = browserState.groups || [];
    const groupsById = new Map(groups.map((g) => [g.id, g]));
    const activeWfId = browserState.activeWorkflowGroupId;
    const activeWfGroup = activeWfId && groupsById.has(activeWfId) ? groupsById.get(activeWfId) : null;

    const row = $('tabRow');
    const strip = $('tabStrip');
    const fixed = $('tabFixed');
    const prevScroll = strip.scrollLeft;
    strip.innerHTML = '';
    fixed.innerHTML = '';
    loadToolIcons();

    if (activeWfGroup) {
      row.classList.add('in-workflow');
      row.style.setProperty('--wf-color', activeWfGroup.color || '#38bdf8');

      const backTab = el('button', 'workflow-back-tab');
      backTab.type = 'button';
      backTab.dataset.kind = 'workflow-back';
      backTab.style.setProperty('--wf-color', activeWfGroup.color || '#38bdf8');
      backTab.title = `Back to Normal View · Drag a tab here to pull it out to Normal View`;
      backTab.appendChild(el('span', '', '← Back'));
      backTab.appendChild(el('span', 'group-dot'));
      backTab.appendChild(el('span', '', activeWfGroup.title));
      backTab.onclick = () => invoke('exit_workflow_view').catch(console.error);
      backTab.oncontextmenu = (e) => {
        e.preventDefault();
        showGroupContext(activeWfGroup);
      };
      fixed.appendChild(backTab);

      const wfTabs = (browserState.tabs || []).filter((t) => t.groupId === activeWfGroup.id);
      fixed.appendChild(renderKeepZone(wfTabs.filter((t) => t.pinned)));
      const wfStacks = buildStacks(wfTabs.filter((t) => !t.pinned));
      const wfDone = new Set();
      for (const tab of wfTabs) {
        if (tab.pinned) continue;
        const h = hostOf(tab.url);
        if (wfStacks.has(h)) {
          if (!wfDone.has(h)) {
            wfDone.add(h);
            strip.appendChild(renderSiteStack(h, wfStacks.get(h)));
          }
        } else {
          strip.appendChild(renderTabNode(tab));
        }
      }
    } else {
      row.classList.remove('in-workflow');
      row.style.removeProperty('--wf-color');

      const renderedGroups = new Set();
      const isLoose = (t) => !(t.groupId && groupsById.has(t.groupId));
      fixed.appendChild(renderKeepZone((browserState.tabs || []).filter((t) => t.pinned && isLoose(t))));
      const looseStacks = buildStacks((browserState.tabs || []).filter((t) => isLoose(t) && !t.pinned));
      const looseDone = new Set();
      for (const tab of browserState.tabs || []) {
        if (tab.pinned && isLoose(tab)) continue;
        const h = isLoose(tab) ? hostOf(tab.url) : '';
        if (h && looseStacks.has(h)) {
          if (!looseDone.has(h)) {
            looseDone.add(h);
            strip.appendChild(renderSiteStack(h, looseStacks.get(h)));
          }
          continue;
        }
        if (tab.groupId && groupsById.has(tab.groupId)) {
          if (renderedGroups.has(tab.groupId)) continue;
          renderedGroups.add(tab.groupId);
          const group = groupsById.get(tab.groupId);
          const groupTabs = (browserState.tabs || []).filter((t) => t.groupId === group.id);
          const chip = renderWorkflowPill(group, groupTabs, tpOn);
          // A plain group (not a TabPaladin workflow) unfolds right here,
          // inside one box so it reads as a unit.
          if (!group.workflowId && !group.collapsed) {
            const box = el('div', 'group-box');
            const inView = viewIds(group);
            box.style.setProperty('--wf-color', group.color || '#38bdf8');
            box.appendChild(chip);
            // The split view's tabs sit together in one frame, in pane order.
            const viewTabs = inView.map((id) => groupTabs.find((x) => x.id === id)).filter(Boolean);
            if (viewTabs.length > 1) {
              const frame = el('div', 'view-box');
              const mark = el('span', 'view-mark', '◫');
              mark.title = `Split view of ${viewTabs.length} tabs`;
              frame.appendChild(mark);
              for (const gt of viewTabs) {
                const node = renderTabNode(gt);
                node.classList.add('in-group', 'in-view');
                frame.appendChild(node);
              }
              box.appendChild(frame);
            }
            // The rest of the group, with tabs of one site folded into a chip.
            const restTabs = groupTabs.filter((gt) => !(viewTabs.length > 1 && viewTabs.includes(gt)));
            const groupStacks = buildStacks(restTabs.filter((gt) => !gt.pinned));
            const groupDone = new Set();
            for (const gt of restTabs) {
              const gh = gt.pinned ? '' : hostOf(gt.url);
              if (gh && groupStacks.has(gh)) {
                if (!groupDone.has(gh)) {
                  groupDone.add(gh);
                  const chipNode = renderSiteStack(gh, groupStacks.get(gh));
                  chipNode.classList.add('in-group');
                  chipNode.dataset.groupId = group.id;
                  box.appendChild(chipNode);
                }
                continue;
              }
              const node = renderTabNode(gt);
              node.classList.add('in-group');
              box.appendChild(node);
            }
            strip.appendChild(box);
          } else {
            strip.appendChild(chip);
          }
        } else {
          strip.appendChild(renderTabNode(tab));
        }
      }
    }

    if (!activeWfGroup) {
      const newGroup = el('div', 'new-group-drop', '＋ New group');
      newGroup.dataset.kind = 'new-group';
      newGroup.title = 'Drop a tab here to start a new group';
      strip.appendChild(newGroup);
    }

    strip.scrollLeft = prevScroll;
    updateTabStripLayout();

    if (browserState.activeTabId && browserState.activeTabId !== lastRenderedActiveTabId) {
      lastRenderedActiveTabId = browserState.activeTabId;
      const activeNode = strip.querySelector('.tab.active, .workflow-tab.active');
      if (activeNode) {
        activeNode.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        updateScrollButtons();
      }
    }

    // RAM badge
    $('ramBadge').textContent = `☾ ${browserState.sleepingCount || 0}`;
    $('ramBadge').title = `${browserState.sleepingCount || 0} unloaded (0 MB RAM) · ${browserState.awakeCount || 0} active tabs`;

    // Integrations visibility (hidden until signed in via Settings)
    // The edition without Home: its Home button opens the built-in TabPaladin.
    $('btnHome').classList.toggle('hidden', !homeOn && !(browserState.publicEdition && tpOn));
    $('btnHome').title = homeOn ? 'Home' : 'Home: your bookmarks, notes and workflows';
    $('btnMode').classList.toggle('hidden', !homeOn);
    $('btnBookmarkCurrent').classList.toggle('hidden', !tpOn);
    $('btnTabPaladin').classList.toggle('hidden', !tpOn);

    // Mode pill
    const modeBtn = $('btnMode');
    const isHttps = browserState.mode === 'https';
    modeBtn.classList.toggle('https', isHttps);
    $('modeLabel').textContent = isHttps ? 'HTTPS' : 'LAN';

    // Sidebar & TabPaladin panel state
    $('btnSidebar').classList.toggle('active', Boolean(browserState.sidebarOpen));
    $('btnTabPaladin').classList.toggle('active', Boolean(browserState.tpPanelOpen));

    // Omnibox URL
    const act = activeTab();
    const omnibox = $('omniboxInput');
    if (act && document.activeElement !== omnibox) {
      const isInternal = act.url.includes('tauri.localhost/newtab.html') || act.url.includes('tauri.localhost/history.html');
      omnibox.value = isInternal ? '' : act.url;
    }

    const schemeIcon = $('omniboxScheme');
    if (act && act.url.startsWith('https://')) {
      schemeIcon.classList.remove('http');
      schemeIcon.title = 'HTTPS connection';
    } else {
      schemeIcon.classList.add('http');
      schemeIcon.title = 'HTTP / Local LAN / Internal page';
    }

    // Tool badges
    const blockedCount = act ? (act.blockedAds || 0) + (act.blockedPopups || 0) : 0;
    const shieldBadge = $('badgeShield');
    shieldBadge.textContent = String(blockedCount);
    shieldBadge.classList.toggle('hidden', blockedCount === 0);

    const mCount = act ? mediaCounts[act.id] || 0 : 0;
    const mediaBadge = $('badgeMedia');
    mediaBadge.textContent = String(mCount);
    mediaBadge.classList.toggle('hidden', mCount === 0);

    const bwBadge = $('badgeBw');
    bwBadge.textContent = String(bwMatchCount);
    bwBadge.classList.toggle('hidden', bwMatchCount === 0);

    const anyDirty = tpOn && groups.some((g) => g.workflowId && g.dirty);
    $('badgeTp').classList.toggle('hidden', !anyDirty);

    const dlBadge = $('badgeDl');
    paintDlBadge(dlBadge);
  }

  async function refreshAuxBadges() {
    const act = activeTab();
    if (!act) return;
    try {
      const matches = await invoke('bitwarden_list_matches', { url: act.url });
      bwMatchCount = Array.isArray(matches) ? matches.length : 0;
    } catch (_) {
      bwMatchCount = 0;
    }
    try {
      const jobs = await invoke('get_downloads');
      activeDlCount = Array.isArray(jobs)
        ? jobs.filter((j) => ['downloading', 'muxing', 'waiting', 'queued', 'paused', 'confirm'].includes(j.status)).length
        : 0;
    } catch (_) {}
    render();
  }

  // Drop options shown over the page while a tab is dragged.
  let overlayTarget = null;
  let lastOverlayMove = 0;
  listen('drag-overlay:target', (evt) => {
    overlayTarget = evt.payload && evt.payload.id ? evt.payload.id : null;
  });

  // What is being dragged, as the tabs it stands for.
  function dragTabs(st) {
    const all = (browserState && browserState.tabs) || [];
    if (st.kind === 'group') return all.filter((t) => t.groupId === st.groupId);
    if (st.kind === 'site') return all.filter((t) => st.tabIds.includes(t.id));
    return all.filter((t) => t.id === st.tabId);
  }

  function dragOptions(st) {
    if (st.kind === 'group' || st.kind === 'site') {
      const groups = (browserState && browserState.groups) || [];
      const tabs = dragTabs(st);
      const tp = Boolean(browserState && browserState.tabpaladinConnected);
      const opts = [];
      if (st.kind === 'group') {
        const g = groups.find((x) => x.id === st.groupId);
        if (!g) return [];
        if (tp && !g.workflowId) opts.push({ id: 'workflow', label: '★ Save as workflow', sub: `Keep these ${tabs.length} tabs and their layout in TabPaladin`, color: '#fbbf24' });
        if (tp && g.workflowId) opts.push({ id: 'workflow-sync', label: '⟳ Sync workflow', sub: 'Send its tabs and layout to TabPaladin', color: '#fbbf24' });
        if (!g.workflowId) opts.push({ id: 'ungroup-all', label: '↩ Ungroup', sub: `Back to ${tabs.length} loose tabs`, color: '#94a3b8' });
        opts.push({ id: 'unload-all', label: '☾ Unload all', sub: 'Free their memory', color: '#7dd3fc' });
      } else {
        opts.push({ id: 'new-group', label: '＋ New group', sub: `Start a group with these ${tabs.length} tabs`, color: '#38bdf8' });
        if (tp) opts.push({ id: 'workflow', label: '★ Save as workflow', sub: 'A group of them, kept in TabPaladin', color: '#fbbf24' });
        for (const g of groups.filter((x) => !x.workflowId && x.id !== st.groupId).slice(0, 5)) {
          opts.push({ id: `group:${g.id}`, label: `→ ${g.title}`, sub: 'Move them all into this group', color: g.color || '#38bdf8' });
        }
        if (st.groupId) opts.push({ id: 'ungroup-all', label: '↩ Out of group', sub: 'Back to loose tabs', color: '#94a3b8' });
      }
      return opts;
    }
    const tab = ((browserState && browserState.tabs) || []).find((t) => t.id === st.tabId);
    if (!tab) return [];
    const inWf = Boolean(browserState.activeWorkflowGroupId);
    const opts = [];
    opts.push(
      tab.pinned
        ? { id: 'unkeep', label: '⏸ Stop keeping active', sub: 'Pause and sleep like other tabs', color: '#34d399' }
        : { id: 'keep', label: '▶ Keep playing', sub: 'Never paused, muted or put to sleep', color: '#34d399' }
    );
    if (inWf) {
      opts.push({ id: 'pull-out', label: '← Move out', sub: 'Out of this workflow, to the normal bar', color: '#38bdf8' });
    } else {
      opts.push({ id: 'new-group', label: '＋ New group', sub: 'Start a group with this tab', color: '#38bdf8' });
      for (const g of (browserState.groups || []).filter((x) => x.id !== tab.groupId).slice(0, 6)) {
        const n = browserState.tabs.filter((t) => t.groupId === g.id).length;
        opts.push({
          id: `group:${g.id}`,
          label: `→ ${g.title}`,
          sub: `Add to this ${g.workflowId ? 'workflow' : 'group'} (${n} tabs)`,
          color: g.color || '#38bdf8',
        });
      }
      if (tab.groupId) {
        opts.push({ id: 'ungroup', label: '↩ Out of group', sub: 'Back to a loose tab', color: '#94a3b8' });
      }
      if (viewOfTab(tab)) {
        opts.push({ id: 'take-out', label: '▭ Out of split view', sub: 'Stays in the group, shows alone again', color: '#a78bfa' });
      }
    }
    opts.push({ id: 'window', label: '↗ New window', sub: 'Open this tab in its own window', color: '#fbbf24' });
    return opts;
  }

  // The grabbed tab follows the mouse inside the tab bar; over the page the
  // drop-options window draws it.
  let ghostNode = null;
  function showGhost(tab) {
    hideGhost();
    if (!tab) return;
    ghostNode = el('div', 'tab-ghost');
    if (tab.favicon) {
      const img = el('img', 'tab-fav');
      img.src = tab.favicon;
      img.alt = '';
      ghostNode.appendChild(img);
    }
    ghostNode.appendChild(el('span', '', tab.title || tab.url || 'Tab'));
    document.body.appendChild(ghostNode);
  }
  function moveGhost(e) {
    if (!ghostNode) return;
    ghostNode.style.transform = `translate(${e.clientX + 10}px, ${e.clientY + 8}px)`;
  }
  function hideGhost() {
    if (ghostNode) ghostNode.remove();
    ghostNode = null;
  }

  // A tab can be snapped next to what is in view when that is a tab of a
  // plain group: split views live in groups only.
  function dropZones(tab) {
    if (!tab || !browserState) return false;
    const active = browserState.tabs.find((t) => t.id === browserState.activeTabId);
    // Workflows hold split views too; the layout is saved with the workflow.
    if (!active || !active.groupId || active.pinned || tab.pinned) return false;
    if (active.mpvActive || tab.mpvActive) return false;
    return Boolean(viewOfTab(active)) || active.id !== tab.id;
  }

  async function runManyChoice(id, st) {
    const tabs = dragTabs(st);
    const ids = tabs.map((t) => t.id);
    const groups = (browserState && browserState.groups) || [];
    if (id === 'workflow-sync') {
      await invoke('tabpaladin_update_workflow', { groupId: st.groupId });
    } else if (id === 'workflow') {
      let gid = st.kind === 'group' ? st.groupId : null;
      let title = st.kind === 'group' ? (groups.find((g) => g.id === gid) || {}).title : st.host;
      if (!gid) gid = (await invoke('create_group', { title, color: null, tabIds: ids })).id;
      await invoke('tabpaladin_save_group_as_workflow', { title: title || 'Workflow', groupId: gid });
    } else if (id === 'new-group') {
      await invoke('create_group', { title: st.host || 'Group', color: null, tabIds: ids });
    } else if (id.indexOf('group:') === 0) {
      for (const t of ids) await invoke('reorder_tab', { tabId: t, targetTabId: null, insertAfter: true, targetGroupId: id.slice(6) });
    } else if (id === 'ungroup-all') {
      for (const t of ids) await invoke('assign_tab_group', { tabId: t, groupId: null });
    } else if (id === 'unload-all') {
      for (const t of tabs) if (!t.sleeping) await invoke('unload_tab', { tabId: t.id });
    }
  }

  function runOverlayChoice(id, st, dt) {
    if (st.kind === 'group' || st.kind === 'site') {
      runManyChoice(id, st).catch((err) => {
        $('tearOffHint').textContent = String(err);
        $('tearOffHint').classList.remove('hidden');
        setTimeout(() => $('tearOffHint').classList.add('hidden'), 5000);
      });
      return;
    }
    const tabId = st.tabId;
    if (id.indexOf('zone:') === 0) {
      const [, targetTabId, side] = id.split(':');
      invoke('split_drop', { tabId, targetTabId, side }).catch((err) => {
        $('tearOffHint').textContent = String(err);
        $('tearOffHint').classList.remove('hidden');
      });
      return;
    }
    if (id === 'take-out') {
      invoke('view_remove', { tabId }).catch(console.error);
      return;
    }
    const tab = ((browserState && browserState.tabs) || []).find((t) => t.id === tabId);
    if (id === 'keep' || id === 'unkeep') {
      invoke('pin_tab', { tabId, pinned: id === 'keep' }).catch(console.error);
    } else if (id === 'pull-out') {
      invoke('pull_tab_out_of_workflow', { tabId, activate: true, exitView: false }).catch(console.error);
    } else if (id === 'new-group') {
      const count = ((browserState && browserState.groups) || []).length + 1;
      invoke('create_group', { title: `Group ${count}`, color: null, tabIds: [tabId] }).catch(console.error);
    } else if (id === 'ungroup') {
      invoke('assign_tab_group', { tabId, groupId: null }).catch(console.error);
    } else if (id.indexOf('group:') === 0) {
      invoke('reorder_tab', { tabId, targetTabId: null, insertAfter: true, targetGroupId: id.slice(6) }).catch(console.error);
    } else if (id.indexOf('layout:') === 0) {
      if (tab && tab.groupId) {
        const key = id.slice(7);
        invoke('set_group_layout', { groupId: tab.groupId, layout: key === 'none' ? null : key }).catch(console.error);
      }
    } else if (id.indexOf('split:') === 0) {
      const activeId = browserState.activeTabId;
      const count = ((browserState && browserState.groups) || []).length + 1;
      invoke('create_group', {
        title: `Split ${count}`,
        color: null,
        tabIds: [activeId, tabId],
        layout: id.slice(6),
      }).catch(console.error);
    } else if (id === 'window') {
      invoke('detach_tab_to_window', { tabId, screenX: dt.screenX, screenY: dt.screenY }).catch(console.error);
    }
  }

  // Tab strip horizontal scroll & drag-reorder / tear-off wiring
  const tabStrip = $('tabStrip');
  tabStrip.addEventListener('mousedown', (e) => {
    if (e.button === 1) {
      e.preventDefault();
    }
  });
  window.addEventListener('mouseup', (e) => {
    if (e.button === 1) {
      middleDownTarget = null;
    }
  });
  const tabRow = $('tabRow');
  const clearDropMarkers = () => {
    for (const n of tabRow.querySelectorAll('.drop-before, .drop-after, .drop-into-group')) {
      n.classList.remove('drop-before', 'drop-after', 'drop-into-group');
    }
  };

  tabStrip.addEventListener('wheel', (e) => {
    if (tabStrip.scrollWidth > tabStrip.clientWidth + 2) {
      e.preventDefault();
      const delta = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
      tabStrip.scrollLeft += delta;
      updateScrollButtons();
    }
  }, { passive: false });

  $('btnTabScrollLeft').onclick = () => {
    tabStrip.scrollBy({ left: -200, behavior: 'smooth' });
    setTimeout(updateScrollButtons, 180);
  };
  $('btnTabScrollRight').onclick = () => {
    tabStrip.scrollBy({ left: 200, behavior: 'smooth' });
    setTimeout(updateScrollButtons, 180);
  };

  tabRow.addEventListener('pointermove', (e) => {
    if (!dragState) return;
    if (!dragState.active) {
      const dist = Math.hypot(e.clientX - dragState.startX, e.clientY - dragState.startY);
      if (dist <= 6) return;
      dragState.active = true;
      clearHoverTimer();
      invoke('hide_workflow_popover').catch(() => {});
      dragState.node.classList.add('dragging');
      {
        // Every drag looks the same: the grabbed thing follows the mouse,
        // and over the page the options for it appear.
        if (dragState.kind !== 'group') tabStrip.classList.add('dragging-tab');
        overlayTarget = null;
        const many = dragState.kind !== 'tab';
        const carried = dragTabs(dragState);
        const first = carried[0];
        const groupTitle = dragState.kind === 'group'
          ? ((((browserState && browserState.groups) || []).find((g) => g.id === dragState.groupId) || {}).title || 'Group')
          : dragState.host;
        const ghost = many
          ? { title: `${groupTitle} · ${carried.length} tabs`, favicon: (carried.find((t) => t.favicon) || {}).favicon || null }
          : first ? { title: first.title || first.url, favicon: first.favicon || null } : null;
        showGhost(ghost ? { title: ghost.title, favicon: ghost.favicon } : null);
        invoke('show_drag_overlay', {
          options: {
            cards: dragOptions(dragState),
            zones: many ? false : dropZones(first),
            ghost,
          },
        }).catch((err) => {
          $('tearOffHint').textContent = `Drop options failed: ${err}`;
        });
      }
      try {
        tabRow.setPointerCapture(dragState.pointerId);
      } catch (_) {}
    }

    const sRect = tabStrip.getBoundingClientRect();
    if (e.clientY <= 68 && e.clientY >= -24) {
      if (e.clientX < sRect.left + 28) {
        tabStrip.scrollLeft -= 14;
        updateScrollButtons();
      } else if (e.clientX > sRect.right - 28) {
        tabStrip.scrollLeft += 14;
        updateScrollButtons();
      }
    }

    const tornOff = e.clientY > 68 || e.clientY < -24 || e.clientX < -30 || e.clientX > window.innerWidth + 30;

    $('tearOffHint').classList.toggle('hidden', !tornOff || dragState.kind !== 'tab');
    clearDropMarkers();

    {
      moveGhost(e);
      const now = Date.now();
      if (now - lastOverlayMove > 30) {
        lastOverlayMove = now;
        const overPage = e.clientY > 76;
        emit('drag-overlay:move', overPage ? { x: e.clientX, y: e.clientY } : { x: null, y: null }).catch(() => {});
      }
    }

    if (tornOff) {
      dragState.dropTarget = {
        type: 'detach',
        screenX: Math.round(e.screenX),
        screenY: Math.round(e.screenY),
      };
      return;
    }

    const backNode = tabRow.querySelector('.workflow-back-tab');
    if (backNode && dragState.kind === 'tab') {
      const bRect = backNode.getBoundingClientRect();
      if (e.clientX >= bRect.left - 4 && e.clientX <= bRect.right + 4) {
        backNode.classList.add('drop-into-group');
        dragState.dropTarget = { type: 'pull-out' };
        return;
      }
    }

    dragState.leavesZone = false;
    const keepZone = tabRow.querySelector('.keep-zone');
    if (keepZone && dragState.kind === 'tab') {
      const z = keepZone.getBoundingClientRect();
      const inZone = z.width > 0 && e.clientX >= z.left - 2 && e.clientX <= z.right + 2;
      const fromZone = dragState.node.classList.contains('pinned');
      if (inZone && !fromZone) {
        keepZone.classList.add('drop-into-group');
        dragState.dropTarget = { type: 'keep' };
        return;
      }
      dragState.leavesZone = fromZone && !inZone;
    }

    const newGroupNode = tabStrip.querySelector('.new-group-drop');
    if (newGroupNode && (dragState.kind === 'tab' || dragState.kind === 'site')) {
      const g = newGroupNode.getBoundingClientRect();
      if (g.width > 0 && e.clientX >= g.left - 2 && e.clientX <= g.right + 2) {
        newGroupNode.classList.add('drop-into-group');
        dragState.dropTarget = { type: 'make-group', otherTabId: null };
        return;
      }
    }

    const items = Array.from(tabRow.querySelectorAll('.tab, .workflow-tab:not(.site-stack)'));
    let chosen = null;
    for (const item of items) {
      const r = item.getBoundingClientRect();
      if (e.clientX >= r.left - 3 && e.clientX <= r.right + 3) {
        chosen = { item, rect: r };
        break;
      }
    }
    if (!chosen && items.length > 0) {
      const firstRect = items[0].getBoundingClientRect();
      if (e.clientX < firstRect.left) {
        chosen = { item: items[0], rect: firstRect, forceBefore: true };
      } else {
        const lastItem = items[items.length - 1];
        chosen = { item: lastItem, rect: lastItem.getBoundingClientRect(), forceAfter: true };
      }
    }

    if (!chosen) {
      dragState.dropTarget = null;
      return;
    }

    const { item, rect, forceBefore, forceAfter } = chosen;
    const itemKind = item.dataset.kind;

    if (
      (dragState.kind === 'tab' || dragState.kind === 'site') &&
      itemKind === 'group' &&
      !forceBefore &&
      !forceAfter &&
      e.clientX > rect.left + rect.width * 0.22 &&
      e.clientX < rect.right - rect.width * 0.22
    ) {
      item.classList.add('drop-into-group');
      dragState.dropTarget = { type: 'into-group', groupId: item.dataset.groupId };
      return;
    }

    // A tab dropped on the middle of another loose tab: the two become a group.
    if (
      dragState.kind === 'tab' &&
      itemKind === 'tab' &&
      !forceBefore &&
      !forceAfter &&
      !(browserState && browserState.activeWorkflowGroupId) &&
      item.dataset.tabId !== dragState.tabId &&
      !item.dataset.groupId &&
      !item.classList.contains('pinned') &&
      !dragState.node.classList.contains('pinned') &&
      e.clientX > rect.left + rect.width * 0.3 &&
      e.clientX < rect.right - rect.width * 0.3
    ) {
      item.classList.add('drop-into-group');
      dragState.dropTarget = { type: 'make-group', otherTabId: item.dataset.tabId };
      return;
    }

    const isBefore = forceBefore ? true : forceAfter ? false : e.clientX < rect.left + rect.width / 2;
    item.classList.add(isBefore ? 'drop-before' : 'drop-after');

    const inWf = Boolean(browserState && browserState.activeWorkflowGroupId);
    let targetTabId = null;
    let targetGroupId = inWf ? null : '';
    if (itemKind === 'tab') {
      targetTabId = item.dataset.tabId || null;
      if (!inWf) targetGroupId = item.dataset.groupId || '';
    } else if (itemKind === 'group') {
      targetTabId = isBefore ? (item.dataset.firstTabId || null) : (item.dataset.lastTabId || null);
      if (!inWf) targetGroupId = '';
    }

    dragState.dropTarget = {
      type: 'reorder',
      targetTabId,
      targetGroupId,
      insertAfter: !isBefore,
    };
  });

  const finishTabDrag = (e) => {
    if (!dragState) return;
    const st = dragState;
    dragState = null;

    try {
      if (e && e.pointerId !== undefined && tabRow.hasPointerCapture(e.pointerId)) {
        tabRow.releasePointerCapture(e.pointerId);
      }
    } catch (_) {}

    if (st.node) st.node.classList.remove('dragging');
    tabStrip.classList.remove('dragging-tab');
    hideGhost();
    invoke('hide_drag_overlay').catch(() => {});
    if (st.kind === 'site') {
      clearDropMarkers();
      $('tearOffHint').classList.add('hidden');
      const sitePick = st.active && st.dropTarget && st.dropTarget.type === 'detach' ? overlayTarget : null;
      overlayTarget = null;
      if (st.active) {
        suppressClickUntil = Date.now() + 90;
        const dt = st.dropTarget;
        (async () => {
          if (sitePick) {
            runOverlayChoice(sitePick, st, dt);
            return;
          }
          if (!dt) return;
          if (dt.type === 'into-group') {
            for (const id of st.tabIds) {
              await invoke('reorder_tab', { tabId: id, targetTabId: null, insertAfter: true, targetGroupId: dt.groupId });
            }
          } else if (dt.type === 'make-group') {
            await invoke('create_group', { title: st.host, color: null, tabIds: st.tabIds });
          } else if (dt.type === 'reorder' && !st.tabIds.includes(dt.targetTabId)) {
            // Keep the tabs together and in order at the new place.
            let after = dt.targetTabId;
            let insertAfter = dt.insertAfter;
            for (const id of st.tabIds) {
              await invoke('reorder_tab', { tabId: id, targetTabId: after, insertAfter, targetGroupId: dt.targetGroupId });
              after = id;
              insertAfter = true;
            }
          }
        })().catch(console.error);
      }
      if (deferredRender) {
        deferredRender = false;
        render();
      }
      return;
    }
    const picked = st.active && st.dropTarget && st.dropTarget.type === 'detach' ? overlayTarget : null;
    overlayTarget = null;
    clearDropMarkers();
    $('tearOffHint').classList.add('hidden');

    if (st.active) {
      suppressClickUntil = Date.now() + 90;
      const dt = st.dropTarget;
      if (picked) {
        runOverlayChoice(picked, st, dt);
      } else if (dt) {
        if (st.kind === 'tab' && st.leavesZone && dt.type !== 'detach') {
          invoke('pin_tab', { tabId: st.tabId, pinned: false }).catch(console.error);
        }
        if (dt.type === 'keep' && st.kind === 'tab') {
          invoke('pin_tab', { tabId: st.tabId, pinned: true }).catch(console.error);
        } else if (dt.type === 'make-group' && st.kind === 'tab') {
          const ids = dt.otherTabId ? [dt.otherTabId, st.tabId] : [st.tabId];
          const count = ((browserState && browserState.groups) || []).length + 1;
          invoke('create_group', { title: `Group ${count}`, color: null, tabIds: ids }).catch(console.error);
        } else if (dt.type === 'detach' && st.kind === 'tab') {
          invoke('detach_tab_to_window', {
            tabId: st.tabId,
            screenX: dt.screenX,
            screenY: dt.screenY,
          }).catch(console.error);
        } else if (dt.type === 'pull-out' && st.kind === 'tab') {
          invoke('pull_tab_out_of_workflow', {
            tabId: st.tabId,
            activate: true,
            exitView: true,
          }).catch(console.error);
        } else if (dt.type === 'into-group' && st.kind === 'tab') {
          invoke('reorder_tab', {
            tabId: st.tabId,
            targetTabId: null,
            insertAfter: true,
            targetGroupId: dt.groupId,
          }).catch(console.error);
        } else if (dt.type === 'reorder') {
          if (st.kind === 'tab') {
            invoke('reorder_tab', {
              tabId: st.tabId,
              targetTabId: dt.targetTabId,
              insertAfter: dt.insertAfter,
              targetGroupId: dt.targetGroupId,
            }).catch(console.error);
          } else if (st.kind === 'group') {
            invoke('reorder_group', {
              groupId: st.groupId,
              targetTabId: dt.targetTabId,
              insertAfter: dt.insertAfter,
            }).catch(console.error);
          }
        }
      }
    }

    if (deferredRender) {
      deferredRender = false;
      render();
    }
  };

  tabRow.addEventListener('pointerup', finishTabDrag);
  tabRow.addEventListener('pointercancel', finishTabDrag);

  if (typeof ResizeObserver !== 'undefined') {
    new ResizeObserver(() => updateTabStripLayout()).observe($('tabRow'));
  }

  // Wire controls
  const appWin = window.__TAURI__.window.getCurrentWindow();
  $('btnBrand').onclick = () => invoke('set_sidebar', { open: null, panel: null });
  $('btnWinMin').onclick = () => appWin.minimize();
  $('btnWinMax').onclick = () => appWin.toggleMaximize();
  $('btnWinClose').onclick = () => appWin.close();

  const wireDragSurface = (node) => {
    if (!node) return;
    node.addEventListener('mousedown', (e) => {
      if (e.button !== 0 || e.target !== node) return;
      if (e.detail === 2) {
        appWin.toggleMaximize().catch(() => {});
      } else if (winMaximized) {
        // A maximised window: wait for a real drag, then restore it under
        // the cursor and move it.
        const sx = e.screenX;
        const sy = e.screenY;
        const xRatio = e.clientX / Math.max(1, window.innerWidth);
        const yOffset = e.clientY * (window.devicePixelRatio || 1);
        const stop = () => {
          window.removeEventListener('mousemove', move, true);
          window.removeEventListener('mouseup', stop, true);
        };
        const move = (m) => {
          if (Math.abs(m.screenX - sx) < 5 && Math.abs(m.screenY - sy) < 5) return;
          stop();
          invoke('drag_restore', { xRatio, yOffset }).catch(() => {});
        };
        window.addEventListener('mousemove', move, true);
        window.addEventListener('mouseup', stop, true);
      } else {
        appWin.startDragging().catch(() => {});
      }
    });
  };
  let winMaximized = false;
  appWin.isMaximized().then((v) => { winMaximized = !!v; }).catch(() => {});
  wireDragSurface($('tabDragSpacer'));
  wireDragSurface($('tabRow'));
  wireDragSurface($('tabStrip'));
  // Other empty spots of the two bars move the window too.
  wireDragSurface($('tabFixed'));
  wireDragSurface($('tabStripActions'));
  wireDragSurface($('ramBadge'));
  wireDragSurface($('navRow'));
  wireDragSurface(document.querySelector('.nav-left'));
  wireDragSurface(document.querySelector('.nav-right'));

  listen('window:maximized', (evt) => {
    winMaximized = !!evt.payload;
    $('btnWinMax').textContent = evt.payload ? '❐' : '▢';
  });

  // A newer release of the public edition (never offered to the author's own).
  const checkUpdate = () => invoke('update_check').then((v) => {
    $('btnUpdate').textContent = v ? `Update to ${v}` : '';
    $('btnUpdate').classList.toggle('hidden', !v);
  }).catch((e) => console.warn('update check:', e));
  $('btnUpdate').onclick = () => invoke('update_show').catch(console.error);
  setTimeout(checkUpdate, 8000);
  setInterval(checkUpdate, 6 * 3600 * 1000);

  $('btnNewTab').onclick = () => invoke('create_tab', { url: null, groupId: null, lazy: false });
  $('btnReopenTab').onclick = () => invoke('reopen_closed_tab');
  $('btnSidebar').onclick = () => invoke('set_sidebar', { open: null, panel: null });
  $('btnBack').onclick = () => invoke('go_back');
  $('btnForward').onclick = () => invoke('go_forward');
  $('btnReload').onclick = () => invoke('reload_tab', { tabId: null });
  $('btnHome').onclick = () => invoke('go_home');
  $('btnMode').onclick = () => invoke('switch_connection_mode', { mode: null });
  $('contextDismiss').onclick = dismissContext;

  $('omniboxForm').onsubmit = (e) => {
    e.preventDefault();
    const val = $('omniboxInput').value.trim();
    invoke('navigate_tab', { tabId: null, url: val || 'home://newtab' }).catch(console.error);
  };

  $('btnBookmarkCurrent').onclick = async () => {
    try {
      await invoke('tabpaladin_save_tab_bookmark', { tabId: null });
      $('btnBookmarkCurrent').style.color = '#34d399';
      setTimeout(() => { $('btnBookmarkCurrent').style.color = ''; }, 1400);
    } catch (err) {
      alert(String(err));
    }
  };

  $('btnHistory').onclick = () => invoke('open_history').catch(console.error);
  $('btnShield').onclick = () => invoke('set_sidebar', { open: null, panel: 'shield' });
  $('btnMedia').onclick = () => invoke('set_sidebar', { open: null, panel: 'media' });
  $('btnDownloads').onclick = () => {
    dlDoneUnseen = false;
    renderToolBadges();
    invoke('set_sidebar', { open: null, panel: 'media' });
  };
  $('btnBitwarden').onclick = () => invoke('set_sidebar', { open: null, panel: 'bitwarden' });
  $('btnTabPaladin').onclick = () => invoke('toggle_tp_panel', { open: null });
  $('btnTabPaladin').oncontextmenu = (e) => {
    e.preventDefault();
    invoke('open_tabpaladin_tab').catch(console.error);
  };
  $('btnSettings').onclick = () => invoke('set_sidebar', { open: null, panel: 'settings' });

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') dismissContext();
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'l') {
      e.preventDefault();
      window.__focusOmnibox();
    }
    if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'h') {
      e.preventDefault();
      invoke('open_history').catch(console.error);
    }
  });

  listen('browser:state', (evt) => {
    const prevUrl = activeTab() && activeTab().url;
    browserState = evt.payload;
    render();
    const nextUrl = activeTab() && activeTab().url;
    if (prevUrl !== nextUrl) refreshAuxBadges();
  });

  // These fire often (a recording reports progress every second). Re-rendering the whole tab strip
  // for them made the tabs flicker and swallowed clicks, so they only touch their own badges.
  // Real site icons on the Bitwarden and TabPaladin toolbar buttons.
  let toolIconsFor = '';
  function loadToolIcons() {
    if (!browserState) return;
    const key = `${browserState.tabpaladinConnected}|${browserState.mode || ''}`;
    if (key === toolIconsFor) return;
    toolIconsFor = key;
    invoke('get_service_icons')
      .then((icons) => {
        const put = (btnId, uri) => {
          const span = $(btnId) && $(btnId).querySelector('span');
          if (!span || !uri) return;
          const img = document.createElement('img');
          img.src = uri;
          img.alt = '';
          img.draggable = false;
          img.style.cssText = 'width:16px;height:16px;border-radius:3px;object-fit:contain;display:block;pointer-events:none;';
          span.textContent = '';
          span.appendChild(img);
        };
        put('btnBitwarden', icons && icons.bitwarden);
        put('btnTabPaladin', icons && icons.tabpaladin);
      })
      .catch(() => {
        toolIconsFor = '';
      });
  }

  function paintDlBadge(badge) {
    badge.textContent = activeDlCount ? String(activeDlCount) : '✓';
    badge.classList.toggle('hidden', activeDlCount === 0 && !dlDoneUnseen);
  }

  function renderToolBadges() {
    loadToolIcons();
    const act = activeTab();
    const mCount = act ? mediaCounts[act.id] || 0 : 0;
    const mediaBadge = $('badgeMedia');
    mediaBadge.textContent = String(mCount);
    mediaBadge.classList.toggle('hidden', mCount === 0);
    const dlBadge = $('badgeDl');
    paintDlBadge(dlBadge);
  }

  listen('media:updated', (evt) => {
    if (evt.payload && evt.payload.counts) {
      mediaCounts = evt.payload.counts;
      renderToolBadges();
    }
  });

  let knownDone = new Set();
  listen('downloads:updated', (evt) => {
    const jobs = evt.payload || [];
    const n = jobs.filter((j) => ['downloading', 'muxing', 'waiting', 'queued', 'paused', 'confirm'].includes(j.status)).length;
    const listOpen = browserState && browserState.sidebarOpen && browserState.sidebarPanel === 'media';
    const done = new Set(jobs.filter((j) => j.status === 'completed').map((j) => j.id));
    const fresh = knownDone && [...done].some((id) => !knownDone.has(id));
    knownDone = done;
    const unseen = !listOpen && done.size > 0 && (dlDoneUnseen || Boolean(fresh));
    if (n > activeDlCount) {
      $('btnDownloads').animate(
        [{ transform: 'scale(1)' }, { transform: 'scale(1.35)' }, { transform: 'scale(1)' }],
        { duration: 380, iterations: 2 },
      );
    }
    if (n !== activeDlCount || unseen !== dlDoneUnseen) {
      activeDlCount = n;
      dlDoneUnseen = unseen;
      renderToolBadges();
    }
  });

  listen('bitwarden:updated', () => refreshAuxBadges());

  invoke('get_browser_state').then((st) => {
    browserState = st;
    render();
    refreshAuxBadges();
  });
})();
