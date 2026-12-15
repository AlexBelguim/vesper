(() => {
  const { invoke } = window.__TAURI__.core;
  const $ = (id) => document.getElementById(id);
  const PAGE = 200;
  let shown = [];
  let total = 0;
  let query = '';
  let ask = 0;

  const dayName = (ms) => {
    const d = new Date(ms);
    const today = new Date();
    const start = (x) => new Date(x.getFullYear(), x.getMonth(), x.getDate()).getTime();
    const diff = Math.round((start(today) - start(d)) / 86400000);
    if (diff === 0) return 'Today';
    if (diff === 1) return 'Yesterday';
    return d.toLocaleDateString(undefined, { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' });
  };
  const hostOf = (url) => {
    try { return new URL(url).host.replace(/^www\./, ''); } catch (_) { return url; }
  };

  function render() {
    const list = $('list');
    list.textContent = '';
    if (!shown.length) {
      const e = document.createElement('div');
      e.className = 'empty';
      e.textContent = query ? 'Nothing found.' : 'No history yet. Pages you visit from now on show up here.';
      list.appendChild(e);
    }
    let day = '';
    for (const v of shown) {
      const name = dayName(v.atMs);
      if (name !== day) {
        day = name;
        const h = document.createElement('h2');
        h.textContent = name;
        list.appendChild(h);
      }
      const row = document.createElement('div');
      row.className = 'row';
      const time = document.createElement('span');
      time.className = 'time';
      time.textContent = new Date(v.atMs).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
      const ico = document.createElement('img');
      ico.className = 'ico';
      ico.loading = 'lazy';
      ico.alt = '';
      try { ico.src = new URL('/favicon.ico', v.url).href; } catch (_) {}
      ico.onerror = () => { ico.style.visibility = 'hidden'; };
      const txt = document.createElement('div');
      txt.className = 'txt';
      const title = document.createElement('span');
      title.className = 'title';
      title.textContent = v.title || v.url;
      const host = document.createElement('span');
      host.className = 'host';
      host.textContent = hostOf(v.url);
      txt.append(title, host);
      const del = document.createElement('button');
      del.className = 'del';
      del.textContent = '✕';
      del.title = 'Remove from history';
      del.onclick = async (e) => {
        e.stopPropagation();
        await invoke('history_delete', { url: v.url, atMs: v.atMs });
        shown = shown.filter((x) => x !== v);
        total -= 1;
        render();
      };
      row.title = v.url;
      // Click: open in a new tab and go there. Middle-click or Ctrl: open behind.
      const open = (behind) => invoke('create_tab', { url: v.url, groupId: null, lazy: false, activate: !behind }).catch(console.error);
      row.onclick = (e) => open(e.ctrlKey || e.metaKey);
      row.onauxclick = (e) => { if (e.button === 1) { e.preventDefault(); open(true); } };
      row.append(time, ico, txt, del);
      list.appendChild(row);
    }
    $('count').textContent = total ? `${total.toLocaleString()} ${total === 1 ? 'visit' : 'visits'}${query ? ' found' : ''}` : '';
    $('more').classList.toggle('hidden', shown.length >= total);
  }

  async function load(append) {
    const mine = ++ask;
    const res = await invoke('history_query', { query, offset: append ? shown.length : 0, limit: PAGE });
    if (mine !== ask) return;
    shown = append ? shown.concat(res.visits) : res.visits;
    total = res.total;
    render();
  }

  let timer = null;
  $('q').addEventListener('input', () => {
    clearTimeout(timer);
    timer = setTimeout(() => { query = $('q').value.trim(); load(false); }, 120);
  });
  $('more').onclick = () => load(true);
  $('clearSel').onchange = async () => {
    const v = $('clearSel').value;
    $('clearSel').value = '';
    if (!v) return;
    const what = v === 'all' ? 'all history' : { 1: 'the last hour', 24: 'the last 24 hours', 168: 'the last 7 days' }[v];
    if (!confirm(`Remove ${what}? This cannot be undone.`)) return;
    await invoke('history_clear', { hours: v === 'all' ? null : Number(v) });
    load(false);
  };
  window.addEventListener('focus', () => load(false));
  document.addEventListener('visibilitychange', () => { if (!document.hidden) load(false); });
  load(false);
})();
