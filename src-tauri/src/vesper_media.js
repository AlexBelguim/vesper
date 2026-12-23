// Vesper media hold: lets the browser pause and resume a tab's media.
// Runs in every frame. The top frame is driven from Rust (ExecuteScript);
// child frames follow their parent through postMessage.
(function () {
  'use strict';
  if (window.__vesperMedia) return;
  var isTop = window === window.top;
  var held = [];
  var streams = [];
  var banner = null;
  var bannerTimer = null;

  // Remember mic/camera/screen captures: a tab in a call is never paused.
  try {
    var md = navigator.mediaDevices;
    var wrap = function (name) {
      if (!md || typeof md[name] !== 'function') return;
      var orig = md[name].bind(md);
      md[name] = function () {
        return orig.apply(null, arguments).then(function (s) {
          try { streams.push(s); } catch (_) {}
          return s;
        });
      };
    };
    wrap('getUserMedia');
    wrap('getDisplayMedia');
  } catch (_) {}

  function capturing() {
    streams = streams.filter(function (s) {
      try {
        return s.getTracks().some(function (t) { return t.readyState === 'live'; });
      } catch (_) {
        return false;
      }
    });
    return streams.length > 0;
  }

  function mediaEls() {
    try {
      return Array.prototype.slice.call(document.querySelectorAll('video,audio'));
    } catch (_) {
      return [];
    }
  }

  function relay(cmd) {
    for (var i = 0; i < window.frames.length; i++) {
      try { window.frames[i].postMessage({ __vesperMedia: cmd }, '*'); } catch (_) {}
    }
  }

  var api = {
    playing: function () {
      return mediaEls().some(function (m) { return !m.paused && !m.ended && m.readyState > 2; });
    },
    // Returns 'call' when the tab is capturing and must be left alone.
    pause: function () {
      if (capturing()) return 'call';
      mediaEls().forEach(function (m) {
        if (m.paused || m.ended) return;
        try {
          m.pause();
          if (held.indexOf(m) < 0) held.push(m);
        } catch (_) {}
      });
      relay('pause');
      return 'ok';
    },
    // Play again what Vesper paused; what the user paused stays paused.
    resume: function () {
      var list = held;
      held = [];
      list.forEach(function (m) {
        try {
          if (m.isConnected && m.paused) {
            var p = m.play();
            if (p && p.catch) p.catch(function () {});
          }
        } catch (_) {}
      });
      relay('resume');
      api.clearNotice();
      return 'ok';
    },
    // Forget what was paused without playing it.
    release: function () {
      held = [];
      relay('release');
      api.clearNotice();
      return 'ok';
    },
    notice: function (text, seconds) {
      api.clearNotice();
      if (!isTop) return;
      try {
        var host = document.fullscreenElement || document.body || document.documentElement;
        banner = document.createElement('div');
        var s = banner.style;
        s.cssText = 'position:fixed;top:18px;left:50%;transform:translateX(-50%);z-index:2147483647;' +
          'background:rgba(13,16,22,0.94);color:#f4f6fa;font:500 14px/1.4 Segoe UI,Arial,sans-serif;' +
          'padding:10px 18px;border-radius:12px;border:1px solid rgba(255,255,255,0.18);' +
          'box-shadow:0 8px 28px rgba(0,0,0,0.5);pointer-events:none;white-space:nowrap;';
        var left = seconds;
        var draw = function () {
          banner.textContent = left == null ? text : text.replace('%s', String(left));
        };
        draw();
        if (left != null) {
          bannerTimer = setInterval(function () {
            left = Math.max(0, left - 1);
            if (banner) draw();
          }, 1000);
        }
        host.appendChild(banner);
      } catch (_) {}
    },
    clearNotice: function () {
      if (bannerTimer) { clearInterval(bannerTimer); bannerTimer = null; }
      if (banner) {
        try { banner.remove(); } catch (_) {}
        banner = null;
      }
    },
    // Countdown before the idle pause; only when something is playing here.
    warn: function (seconds) {
      if (!isTop || !api.playing()) return 'idle';
      api.notice('Still watching? Pausing in %s s. Move the mouse to keep playing.', seconds);
      return 'ok';
    }
  };
  window.__vesperMedia = api;

  if (!isTop) {
    window.addEventListener('message', function (e) {
      if (e.source !== window.parent || !e.data) return;
      var cmd = e.data.__vesperMedia;
      if (cmd === 'pause' || cmd === 'resume' || cmd === 'release') {
        try { window.__vesperMedia[cmd](); } catch (_) {}
      }
    });
  }
})();

// A resize must not start what was paused: players such as YouTube Shorts press
// play again when the window is restored, maximized or snapped.
(function () {
  'use strict';
  try {
    if (window.__vesperStayPaused) return;
    window.__vesperStayPaused = true;
    var seen = [];
    var quietUntil = 0;
    var inputAt = 0;
    var input = function (e) { if (e.isTrusted) inputAt = Date.now(); };
    window.addEventListener('pointerdown', input, true);
    window.addEventListener('keydown', input, true);
    window.addEventListener('resize', function () {
      seen = seen.filter(function (m) { return m.isConnected; });
      // Only when something here has played and all of it is paused now.
      if (seen.length && seen.every(function (m) { return m.paused; })) {
        quietUntil = Date.now() + 1500;
      }
    }, true);
    document.addEventListener('play', function (e) {
      var m = e.target;
      if (!m || typeof m.pause !== 'function') return;
      // A click or key press in the page means the user asked for it.
      if (Date.now() < quietUntil && Date.now() - inputAt > 1000) {
        try { m.pause(); } catch (_) {}
        return;
      }
      if (seen.indexOf(m) < 0) seen.push(m);
    }, true);
  } catch (_) {}
})();

// Slim scrollbars in every page and frame, so narrow split panes lose less room.
(function () {
  try {
    if (window.__vesperSlimBars) return;
    window.__vesperSlimBars = true;
    var css =
      '::-webkit-scrollbar{width:8px;height:8px}' +
      '::-webkit-scrollbar-track{background:transparent}' +
      '::-webkit-scrollbar-thumb{background:rgba(128,128,128,.45);border-radius:8px;border:2px solid transparent;background-clip:padding-box}' +
      '::-webkit-scrollbar-thumb:hover{background:rgba(128,128,128,.8);background-clip:padding-box}' +
      '::-webkit-scrollbar-corner{background:transparent}' +
      '::-webkit-scrollbar-button{display:none}';
    var sheet = new CSSStyleSheet();
    sheet.replaceSync(css);
    var add = function () {
      try {
        if (document.adoptedStyleSheets.indexOf(sheet) < 0) {
          document.adoptedStyleSheets = document.adoptedStyleSheets.concat([sheet]);
        }
      } catch (_) {}
    };
    add();
    document.addEventListener('DOMContentLoaded', add);
  } catch (_) {}
})();
