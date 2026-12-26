// Vesper video finder: tells the download panel which videos are on the page, and lets the user
// point at one. Runs in every frame. The top frame is driven from Rust (ExecuteScript); child
// frames follow their parent through postMessage and answer the top frame.
(function () {
  'use strict';
  if (window.__vesperPick) return;
  // Filled in by the app, one per run. Pages can't read it, so they can't ask for the videos of
  // the frames they embed, and Vesper's messages never reach their listeners.
  var KEY = '__VESPER_PICK_KEY__';
  var TAG = '__vesperPick';
  var isTop = window === window.top;

  var picking = false;
  var found = [];      // top only: videos reported for the current scan
  var picked = null;   // top only: { video } or { cancelled: true }
  var round = 0;
  var box = null;
  var label = null;
  var banner = null;
  var sheet = null;
  var pointed = null;  // the video under the pointer
  var nearby = [];     // the page's videos, while picking
  var nearbyAt = 0;

  function postDown(msg) {
    for (var i = 0; i < window.frames.length; i++) {
      try { window.frames[i].postMessage(msg, '*'); } catch (_) {}
    }
  }

  function toTop(msg) {
    if (isTop) return receive(msg);
    try { window.top.postMessage(msg, '*'); } catch (_) {}
  }

  function message(extra) {
    extra[TAG] = KEY;
    return extra;
  }

  // Players built as web components keep their <video> in a shadow root.
  function videos() {
    var out = [];
    var walk = function (root) {
      var all = root.querySelectorAll('*');
      for (var i = 0; i < all.length; i++) {
        if (all[i].tagName === 'VIDEO') out.push(all[i]);
        if (all[i].shadowRoot) walk(all[i].shadowRoot);
      }
    };
    try { walk(document); } catch (_) {}
    return out;
  }

  function info(v) {
    var r = v.getBoundingClientRect();
    var w = Math.max(0, Math.min(r.right, window.innerWidth) - Math.max(r.left, 0));
    var h = Math.max(0, Math.min(r.bottom, window.innerHeight) - Math.max(r.top, 0));
    var style = window.getComputedStyle(v);
    var hidden = style.visibility === 'hidden' || Number(style.opacity) === 0;
    var sources = [v.currentSrc, v.src];
    var tags = v.querySelectorAll('source');
    for (var i = 0; i < tags.length; i++) sources.push(tags[i].src);
    return {
      src: String(v.currentSrc || v.src || ''),
      sources: sources.filter(Boolean).map(String).slice(0, 8),
      duration: isFinite(v.duration) && v.duration > 0 ? v.duration : null,
      live: v.duration === Infinity,
      width: v.videoWidth || 0,
      height: v.videoHeight || 0,
      area: hidden ? 0 : Math.round(w * h),
      playing: !v.paused && !v.ended && v.readyState > 2,
      muted: !!(v.muted || v.volume === 0),
      looped: !!v.loop,
      frame: String(location.origin),
    };
  }

  // The video under a point, even when a player's controls or an overlay cover it.
  function videoAt(x, y) {
    // Finding them walks the whole page: not for every mouse move.
    if (Date.now() - nearbyAt > 500) {
      nearby = videos();
      nearbyAt = Date.now();
    }
    var inside = nearby.filter(function (v) {
      var r = v.getBoundingClientRect();
      return r.width > 20 && r.height > 20 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    });
    var stack = document.elementsFromPoint(x, y);
    for (var i = 0; i < stack.length; i++) {
      if (inside.indexOf(stack[i]) >= 0) return stack[i];
    }
    inside.sort(function (a, b) {
      var ra = a.getBoundingClientRect(), rb = b.getBoundingClientRect();
      return ra.width * ra.height - rb.width * rb.height;
    });
    return inside[0] || null;
  }

  function clock(secs) {
    if (!isFinite(secs) || secs <= 0) return '';
    var h = Math.floor(secs / 3600), m = Math.floor((secs % 3600) / 60), s = Math.floor(secs % 60);
    var two = function (n) { return (n < 10 ? '0' : '') + n; };
    return h ? h + ':' + two(m) + ':' + two(s) : m + ':' + two(s);
  }

  function element(css) {
    var el = document.createElement('div');
    el.style.cssText = css;
    return el;
  }

  function attach(el) {
    var host = document.fullscreenElement || document.documentElement;
    if (el.parentNode !== host) host.appendChild(el);
  }

  function highlight(v) {
    pointed = v;
    if (!v) {
      if (box) box.remove();
      return;
    }
    if (!box) {
      box = element('position:fixed;box-sizing:border-box;pointer-events:none;z-index:2147483646;' +
        'border:3px solid #38bdf8;background:rgba(56,189,248,.16);border-radius:6px;');
      label = element('position:absolute;left:6px;top:6px;padding:4px 10px;border-radius:8px;white-space:nowrap;' +
        'background:rgba(13,16,22,.92);color:#f4f6fa;font:600 12px/1.4 Segoe UI,Arial,sans-serif;');
      box.appendChild(label);
    }
    var r = v.getBoundingClientRect();
    box.style.left = r.left + 'px';
    box.style.top = r.top + 'px';
    box.style.width = r.width + 'px';
    box.style.height = r.height + 'px';
    // Keep the label in view when the video starts above or left of the window.
    label.style.left = Math.max(6, 6 - r.left) + 'px';
    label.style.top = Math.max(6, 6 - r.top) + 'px';
    var about = [v.videoWidth ? v.videoWidth + '×' + v.videoHeight : '', clock(v.duration)].filter(Boolean);
    label.textContent = ['Click to pick this video'].concat(about).join(' · ');
    attach(box);
  }

  function crosshair(on) {
    try {
      if (!sheet) {
        sheet = new CSSStyleSheet();
        sheet.replaceSync('*{cursor:crosshair !important}');
      }
      var others = document.adoptedStyleSheets.filter(function (s) { return s !== sheet; });
      document.adoptedStyleSheets = on ? others.concat([sheet]) : others;
    } catch (_) {}
  }

  function enter() {
    picking = true;
    crosshair(true);
    if (isTop) {
      banner = element('position:fixed;left:50%;bottom:24px;transform:translateX(-50%);z-index:2147483647;' +
        'pointer-events:none;white-space:nowrap;padding:10px 18px;border-radius:12px;' +
        'background:rgba(13,16,22,.94);border:1px solid rgba(255,255,255,.18);color:#f4f6fa;' +
        'font:500 14px/1.4 Segoe UI,Arial,sans-serif;box-shadow:0 8px 28px rgba(0,0,0,.5);');
      banner.textContent = 'Click the video you want to download · Esc to cancel';
      attach(banner);
    }
  }

  function leave() {
    picking = false;
    crosshair(false);
    highlight(null);
    nearby = [];
    nearbyAt = 0;
    if (banner) { banner.remove(); banner = null; }
  }

  function run(cmd, n) {
    if (cmd === 'scan') {
      videos().forEach(function (v) { toTop(message({ video: info(v), round: n })); });
    } else if (cmd === 'start') {
      enter();
    } else if (cmd === 'stop') {
      leave();
    }
    postDown(message({ cmd: cmd, round: n }));
  }

  // Top frame only: what the frames send up.
  function receive(msg) {
    if (msg.video && msg.round === round && found.length < 40) {
      found.push(msg.video);
    } else if (msg.picked && picking) {
      picked = msg.picked;
      run('stop');
    }
  }

  // Registered before any script of the page, so these run first.
  window.addEventListener('message', function (e) {
    var d = e.data;
    if (!d || typeof d !== 'object' || d[TAG] !== KEY) return;
    e.stopImmediatePropagation();
    if (d.cmd) {
      if (!isTop && e.source === window.parent) run(d.cmd, d.round);
    } else if (isTop) {
      receive(d);
    }
  }, true);

  // While picking, clicks choose a video instead of reaching the page.
  var swallow = function (e) {
    if (!picking) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (e.type === 'contextmenu') {
      toTop(message({ picked: { cancelled: true } }));
    } else if (e.type === 'click' && e.isTrusted && e.button === 0) {
      var v = videoAt(e.clientX, e.clientY);
      if (v) toTop(message({ picked: { video: info(v) } }));
    }
  };
  ['pointerdown', 'mousedown', 'pointerup', 'mouseup', 'click', 'dblclick', 'auxclick', 'contextmenu']
    .forEach(function (type) { window.addEventListener(type, swallow, true); });
  window.addEventListener('mousemove', function (e) {
    if (picking) highlight(videoAt(e.clientX, e.clientY));
  }, true);
  window.addEventListener('scroll', function () {
    if (picking && pointed) highlight(pointed);
  }, true);
  // The pointer went into an embedded player, or out of this one.
  window.addEventListener('mouseover', function (e) {
    if (picking && e.target && e.target.tagName === 'IFRAME') highlight(null);
  }, true);
  window.addEventListener('mouseout', function (e) {
    if (picking && !e.relatedTarget) highlight(null);
  }, true);
  window.addEventListener('keydown', function (e) {
    if (!picking || e.key !== 'Escape') return;
    e.preventDefault();
    e.stopImmediatePropagation();
    toTop(message({ picked: { cancelled: true } }));
  }, true);

  Object.defineProperty(window, '__vesperPick', {
    value: {
      scan: function (k) {
        if (k !== KEY) return null;
        found = [];
        round += 1;
        run('scan', round);
        return round;
      },
      start: function (k) {
        if (k !== KEY) return null;
        picked = null;
        run('start');
        return true;
      },
      stop: function (k) {
        if (k !== KEY) return null;
        run('stop');
        return true;
      },
      read: function (k) {
        return k === KEY ? { videos: found, picking: picking, picked: picked } : null;
      },
    },
  });
})();
