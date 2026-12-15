(function () {
  const { invoke } = window.__TAURI__.core;
  const { listen, emit } = window.__TAURI__.event;

  let currentData = null;
  let dragRowState = null;

  const $ = (id) => document.getElementById(id);

  function el(tag, cls, text) {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  }

  function render() {
    if (!currentData || !currentData.group) return;
    const { group, activeTabId, tabs } = currentData;
    const isStack = currentData.mode === 'stack';
    $('popEnter').classList.toggle('hidden', isStack || !group.workflowId);
    const root = $('popoverRoot');
    root.style.setProperty('--wf-color', group.color || '#38bdf8');
    $('popTitle').textContent = group.title || 'Workflow';
    $('popCount').textContent = `${(tabs || []).length}`;

    const list = $('popList');
    list.innerHTML = '';

    // A group's split view: a small picture of how its panes are laid out.
    const inView = new Set();
    if (!isStack && group.view) {
      const byId = new Map((tabs || []).map((t) => [t.id, t]));
      const draw = (n) => {
        if (n.kind === 'leaf') {
          const t = byId.get(n.tabId);
          if (n.tabId) inView.add(n.tabId);
          const cell = el('div', 'pv-cell');
          if (n.tabId === activeTabId) cell.classList.add('active');
          if (t && t.favicon) {
            const img = el('img', 'pop-fav');
            img.src = t.favicon;
            img.alt = '';
            cell.appendChild(img);
          }
          cell.appendChild(el('span', 'pv-name', (t && (t.title || t.url)) || (n.tabId ? 'Tab' : 'free')));
          if (n.locked) cell.classList.add('locked');
          if (n.tabId) cell.onclick = () => invoke('open_workflow_tab_from_popover', { tabId: n.tabId }).catch(console.error);
          return cell;
        }
        const box = el('div', n.dir === 'h' ? 'pv-split pv-h' : 'pv-split pv-v');
        const kids = n.children || [n.a, n.b];
        const sizes = n.sizes && n.sizes.length === kids.length ? n.sizes : kids.map(() => 1 / kids.length);
        kids.forEach((kid, idx) => {
          const part = draw(kid);
          part.style.flex = `${sizes[idx]} 1 0`;
          box.appendChild(part);
        });
        return box;
      };
      const wrap = el('div', 'pv-wrap');
      wrap.appendChild(draw(group.view));
      list.appendChild(wrap);
    }

    for (const tab of tabs || []) {
      const row = el('div', 'pop-row');
      if (tab.id === activeTabId) row.classList.add('active');
      if (tab.sleeping) row.classList.add('sleeping');
      if (inView.has(tab.id)) row.classList.add('in-view');

      if (tab.favicon) {
        const img = el('img', 'pop-fav');
        img.src = tab.favicon;
        img.alt = '';
        row.appendChild(img);
      } else {
        const ch = (tab.title || tab.url || 'N').trim().charAt(0).toUpperCase() || 'N';
        row.appendChild(el('span', 'pop-fav-fallback', ch));
      }

      row.appendChild(el('span', 'pop-row-title', tab.title || tab.url || 'Tab'));

      if (tab.sleeping) {
        row.appendChild(el('span', 'pop-sleep', '☾'));
      }

      // Quick buttons, shown on the row under the mouse.
      const acts = el('span', 'pop-acts');
      const quick = (glyph, title, fn, cls) => {
        const b = el('button', 'pop-pull' + (cls ? ' ' + cls : ''), glyph);
        b.type = 'button';
        b.title = title;
        b.onclick = (e) => {
          e.stopPropagation();
          Promise.resolve(fn(b)).catch(console.error);
        };
        b.addEventListener('pointerdown', (e) => e.stopPropagation());
        acts.appendChild(b);
        return b;
      };
      const keep = quick('▶', tab.pinned ? 'Stop keeping it playing' : 'Keep playing', async (b) => {
        await invoke('pin_tab', { tabId: tab.id });
        tab.pinned = !tab.pinned;
        b.classList.toggle('on', tab.pinned);
      });
      keep.classList.toggle('on', Boolean(tab.pinned));
      if (!tab.sleeping) {
        quick('☾', 'Unload (free memory)', async (b) => {
          await invoke('unload_tab', { tabId: tab.id });
          row.classList.add('sleeping');
          b.remove();
        });
      }
      if (currentData.canSplit && tab.id !== activeTabId) {
        quick('◫', 'Add to the split view, on the right', async () => {
          await invoke('split_drop', { tabId: tab.id, targetTabId: activeTabId, side: 'right' });
          invoke('hide_workflow_popover').catch(() => {});
        });
      }
      quick('↗', isStack ? 'Pull out as its own tab' : 'Move out of the group', async () => {
        if (isStack) await emit('stack:action', { action: 'loose-tab', tabId: tab.id });
        else await invoke('pull_tab_out_of_workflow', { tabId: tab.id, activate: true, exitView: false });
        row.remove();
      });
      quick('✕', 'Close tab', async () => {
        await invoke('close_tab', { tabId: tab.id });
        row.remove();
      }, 'danger');
      row.appendChild(acts);

      row.addEventListener('pointerdown', (e) => {
        if (isStack || e.button !== 0) return;
        dragRowState = {
          tabId: tab.id,
          startX: e.clientX,
          startY: e.clientY,
          pullReady: false,
          row,
        };
      });

      row.onclick = () => {
        if (dragRowState && dragRowState.pullReady) return;
        invoke('open_workflow_tab_from_popover', { tabId: tab.id }).catch(console.error);
      };

      list.appendChild(row);
    }

    if (isStack) {
      const all = el('div', 'pop-row pop-foot');
      all.appendChild(el('span', 'pop-row-title', `Show all ${(tabs || []).length} as tabs`));
      all.onclick = () => {
        emit('stack:action', { action: 'loose-host', host: group.title }).catch(console.error);
        invoke('hide_workflow_popover').catch(() => {});
      };
      list.appendChild(all);
    }
  }

  $('popEnter').onclick = () => {
    if (!currentData || !currentData.group || currentData.mode === 'stack') return;
    invoke('enter_workflow_view', { groupId: currentData.group.id }).catch(console.error);
  };

  window.addEventListener('pointermove', (e) => {
    if (!dragRowState) return;
    const dist = Math.hypot(e.clientX - dragRowState.startX, e.clientY - dragRowState.startY);
    const shouldPull = dist > 20;
    if (shouldPull !== dragRowState.pullReady) {
      dragRowState.pullReady = shouldPull;
      dragRowState.row.classList.toggle('pulling', shouldPull);
      $('popPullBanner').classList.toggle('hidden', !shouldPull);
    }
  });

  const finishRowDrag = () => {
    if (!dragRowState) return;
    const state = dragRowState;
    dragRowState = null;
    state.row.classList.remove('pulling');
    $('popPullBanner').classList.add('hidden');
    if (state.pullReady) {
      invoke('pull_tab_out_of_workflow', {
        tabId: state.tabId,
        activate: true,
        exitView: false,
      }).catch(console.error);
    }
  };
  window.addEventListener('pointerup', finishRowDrag);
  window.addEventListener('pointercancel', finishRowDrag);

  document.documentElement.addEventListener('mouseenter', () => {
    invoke('workflow_popover_hover', { hovering: true }).catch(() => {});
  });
  document.documentElement.addEventListener('mouseleave', () => {
    invoke('workflow_popover_hover', { hovering: false }).catch(() => {});
  });

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      invoke('hide_workflow_popover').catch(() => {});
    }
  });

  listen('workflow-popover:data', (evt) => {
    currentData = evt.payload;
    render();
  });
})();
