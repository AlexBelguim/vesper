// The "What's new" window: the notes of the release on offer, and the button that installs it.
(function () {
  'use strict';
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const $ = (id) => document.getElementById(id);
  const close = () => window.__TAURI__.window.getCurrentWindow().close();

  // Release notes are "**Heading**" lines and "- " bullets; anything else is a paragraph.
  // Only text goes in: the notes come from the internet.
  const render = (notes) => {
    let list = null;
    for (const line of notes.split(/\r?\n/)) {
      if (!line.trim()) continue;
      const bullet = line.match(/^\s*[-*] (.*)/);
      const heading = line.match(/^\s*(?:#+\s*(.*)|\*\*(.*)\*\*)\s*$/);
      if (bullet) {
        if (!list) list = $('notes').appendChild(document.createElement('ul'));
        list.appendChild(document.createElement('li')).textContent = bullet[1].replace(/\*\*/g, '');
      } else {
        list = null;
        const el = document.createElement(heading ? 'h2' : 'p');
        el.textContent = heading ? heading[1] || heading[2] : line;
        $('notes').appendChild(el);
      }
    }
  };

  invoke('update_info').then((info) => {
    if (!info) return close();
    $('title').textContent = `Vesper ${info.version} (you have ${info.current})`;
    render(info.notes || 'No notes for this version.');
  });

  listen('update:progress', (evt) => { $('status').textContent = `Downloading ${evt.payload}%`; });
  $('later').onclick = close;
  $('install').onclick = () => {
    $('install').disabled = true;
    $('status').textContent = 'Downloading…';
    invoke('update_install').catch((e) => {
      $('status').textContent = String(e);
      $('install').disabled = false;
    });
  };
  window.addEventListener('keydown', (e) => { if (e.key === 'Escape') close(); });
})();
