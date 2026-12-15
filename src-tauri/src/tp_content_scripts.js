(function () {
  'use strict';
  if (window !== window.top) return;

  function whenRootReady(fn) {
    if (document.documentElement) {
      try { fn(); } catch (_) {}
      return;
    }
    var done = false;
    var run = function () {
      if (done || !document.documentElement) return;
      done = true;
      try { fn(); } catch (_) {}
    };
    document.addEventListener('DOMContentLoaded', run, { once: true });
    document.addEventListener('readystatechange', run);
    var timer = setInterval(function () {
      if (document.documentElement) {
        clearInterval(timer);
        run();
      }
    }, 50);
  }

  function invoke(cmd, args) {
    if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.core.invoke) {
      return window.__TAURI__.core.invoke(cmd, args);
    }
    return Promise.reject(new Error('Tauri core invoke unavailable'));
  }

  // 1. TabPaladin YouTube Save Button + Folder Shorts Playlist
  try {
    var isYouTube = /(^|\.)youtube\.com$/i.test(location.hostname);
    if (isYouTube && window.__tpYouTubeSaveMounted) {
      if (typeof window.__tpYouTubeRefresh === 'function') {
        window.__tpYouTubeRefresh();
      }
    } else if (isYouTube && !window.__tpYouTubeSaveMounted) {
      window.__tpYouTubeSaveMounted = true;
      var YT_CLASS = 'tp-yt-save';
      var WATCH_ROW = [
        'ytd-watch-metadata #top-level-buttons-computed',
        '#above-the-fold #top-level-buttons-computed',
        'ytd-watch-metadata #actions ytd-menu-renderer',
        '#actions #top-level-buttons-computed'
      ];
      var SHORTS_LIKE = [
        'ytd-shorts like-button-view-model',
        'ytd-shorts #like-button',
        'ytd-shorts ytd-like-button-renderer',
        'like-button-view-model',
        'ytd-reel-video-renderer #like-button'
      ];
      var ICON_PATH = 'M12 2.5 4 6v6c0 4.6 3.4 8.6 8 9.5 4.6-.9 8-4.9 8-9.5V6l-8-3.5Zm-1 13.2-3.6-3.6 1.4-1.4 2.2 2.2 4.8-4.8 1.4 1.4-6.2 6.2Z';

      var svgIcon = function () {
        var ns = 'http://www.w3.org/2000/svg';
        var svg = document.createElementNS(ns, 'svg');
        svg.setAttribute('viewBox', '0 0 24 24');
        svg.setAttribute('width', '20');
        svg.setAttribute('height', '20');
        svg.setAttribute('aria-hidden', 'true');
        var path = document.createElementNS(ns, 'path');
        path.setAttribute('d', ICON_PATH);
        path.setAttribute('fill', 'currentColor');
        svg.appendChild(path);
        return svg;
      };

      var pageTitle = function () {
        var h = document.querySelector('ytd-watch-metadata h1, ytd-reel-video-renderer[is-active] h2');
        var text = (h && h.textContent ? h.textContent.trim() : '') || document.title.replace(/\s*-\s*YouTube\s*$/, '');
        return text.slice(0, 500);
      };

      var makeButton = function (vertical, floating) {
        var b = document.createElement('button');
        b.type = 'button';
        b.className = YT_CLASS;
        b.title = 'Save to a TabPaladin folder';
        var label = document.createElement('span');
        label.textContent = 'Save';
        if (vertical) {
          var circle = document.createElement('span');
          Object.assign(circle.style, {
            display: 'flex', alignItems: 'center', justifyContent: 'center',
            width: '48px', height: '48px', borderRadius: '50%',
            background: 'var(--yt-spec-badge-chip-background, rgba(255,255,255,0.1))'
          });
          var icon = svgIcon();
          icon.setAttribute('width', '24');
          icon.setAttribute('height', '24');
          circle.appendChild(icon);
          b.appendChild(circle);
          b.appendChild(label);
          Object.assign(b.style, {
            display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '6px',
            border: '0', padding: '0', margin: '0 0 16px', background: 'transparent',
            cursor: 'pointer', color: 'var(--yt-spec-text-primary, #f1f1f1)',
            font: '400 12px Roboto, Arial, sans-serif'
          });
        } else {
          b.appendChild(svgIcon());
          b.appendChild(label);
          Object.assign(b.style, {
            display: 'inline-flex', alignItems: 'center', justifyContent: 'center', gap: '6px',
            border: '0', cursor: 'pointer', font: '500 14px Roboto, Arial, sans-serif',
            color: 'var(--yt-spec-text-primary, #f1f1f1)',
            background: 'var(--yt-spec-badge-chip-background, rgba(255,255,255,0.1))'
          });
        }
        if (floating) {
          Object.assign(b.style, {
            position: 'fixed', right: '24px', bottom: '24px', zIndex: '2147483000',
            height: '40px', borderRadius: '20px', padding: '0 16px',
            background: '#3d5afe', color: '#fff', boxShadow: '0 4px 14px rgba(0,0,0,0.4)'
          });
        } else if (!vertical) {
          Object.assign(b.style, {
            height: '36px', borderRadius: '18px', padding: '0 14px', marginLeft: '8px', flex: 'none'
          });
        }
        b.addEventListener('click', function (e) {
          e.preventDefault();
          e.stopPropagation();
          label.textContent = '…';
          invoke('tp_open_save', { url: location.href, title: pageTitle() }).then(function (reply) {
            label.textContent = reply && reply.ok ? 'Save' : 'Error';
            if (!(reply && reply.ok)) setTimeout(function () { label.textContent = 'Save'; }, 2500);
          }, function () {
            label.textContent = 'Error';
            setTimeout(function () { label.textContent = 'Save'; }, 2500);
          });
        });
        return b;
      };

      var onScreen = function (el) {
        var r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 && r.bottom > 0 && r.top < innerHeight && r.right > 0 && r.left < innerWidth;
      };
      var firstVisible = function (selectors) {
        for (var i = 0; i < selectors.length; i++) {
          var nodes = document.querySelectorAll(selectors[i]);
          for (var j = 0; j < nodes.length; j++) {
            if (onScreen(nodes[j])) return nodes[j];
          }
        }
        return null;
      };
      var clippedRows = new WeakSet();
      var drawn = function (el, row) {
        var r = el.getBoundingClientRect();
        var box = (row.closest('#actions') || row.parentElement || row).getBoundingClientRect();
        return r.width > 0 && r.height > 0 && r.left >= box.left - 1 && r.right <= box.right + 1;
      };
      var shortsSlot = function () {
        var like = firstVisible(SHORTS_LIKE);
        var item = like;
        for (var i = 0; item && i < 6; i++, item = item.parentElement) {
          var column = item.parentElement;
          if (!column || column.children.length < 3) continue;
          var c = column.getBoundingClientRect();
          var r = item.getBoundingClientRect();
          if (c.height >= r.height * 2.5) return { column: column, item: item };
        }
        return null;
      };

      var since = 0;
      var sincePath = '';
      var ytQueued = false;
      var schedulePlace = function () {
        if (ytQueued) return;
        ytQueued = true;
        setTimeout(function () {
          ytQueued = false;
          placeButton();
        }, 250);
      };

      var placeButton = function () {
        if (!document.body) { schedulePlace(); return; }
        var watch = location.pathname === '/watch';
        var shorts = location.pathname.indexOf('/shorts/') === 0;
        var floating = document.querySelector('.' + YT_CLASS + '[data-floating]');
        if (!watch && !shorts) {
          if (floating) floating.remove();
          return;
        }
        if (sincePath !== location.pathname) {
          sincePath = location.pathname;
          since = Date.now();
        }
        var placed = false;
        if (watch) {
          var row = firstVisible(WATCH_ROW);
          if (row && !clippedRows.has(row)) {
            placed = true;
            if (!row.querySelector(':scope > .' + YT_CLASS)) {
              var btn = makeButton(false, false);
              row.insertBefore(btn, row.firstElementChild ? row.firstElementChild.nextSibling : null);
              setTimeout(function () {
                if (btn.isConnected && !drawn(btn, row)) {
                  clippedRows.add(row);
                  btn.remove();
                  schedulePlace();
                }
              }, 800);
            }
          }
        } else {
          var slot = shortsSlot();
          if (slot) {
            placed = true;
            if (!slot.column.querySelector(':scope > .' + YT_CLASS)) {
              slot.column.insertBefore(makeButton(true, false), slot.item);
            }
          }
        }
        if (placed) {
          if (floating) floating.remove();
          return;
        }
        if (floating) return;
        if (Date.now() - since < 1500) {
          setTimeout(schedulePlace, 500);
          return;
        }
        var fb = makeButton(false, true);
        fb.dataset.floating = '1';
        document.body.appendChild(fb);
      };

      whenRootReady(function () {
        if (typeof MutationObserver !== 'undefined' && document.documentElement) {
          new MutationObserver(schedulePlace).observe(document.documentElement, { childList: true, subtree: true });
        }
        schedulePlace();
      });
      document.addEventListener('yt-navigate-finish', schedulePlace);
      document.addEventListener('DOMContentLoaded', schedulePlace);

      // Periodic safety check in case YouTube SPA DOM replaces buttons silently
      setInterval(function () {
        var watch = location.pathname === '/watch';
        var shorts = location.pathname.indexOf('/shorts/') === 0;
        if (!watch && !shorts) return;
        if (!document.querySelector('.' + YT_CLASS)) {
          schedulePlace();
        }
      }, 1200);

      // Folder playlist mode on YouTube
      var YT_PANEL = 'tp-yt-playlist';
      var playlist = null;
      var ytTurning = false;
      var ytWheelSum = 0;
      var ytWheelAt = 0;

      var askPlaylist = function (msg) {
        return invoke('tp_youtube_playlist_msg', {
          op: msg.op,
          url: location.href,
          dir: msg.dir != null ? msg.dir : null,
          to: msg.to != null ? msg.to : null
        }).catch(function () { return null; });
      };

      var roundPlaylistBtn = function (text, title, dir) {
        var b = document.createElement('button');
        b.type = 'button';
        b.textContent = text;
        b.title = title;
        b.dataset.dir = String(dir);
        Object.assign(b.style, {
          width: '56px', height: '56px', borderRadius: '50%', border: '0', cursor: 'pointer', fontSize: '22px',
          color: 'var(--yt-spec-text-primary, #f1f1f1)', background: 'var(--yt-spec-badge-chip-background, rgba(255,255,255,0.1))'
        });
        b.addEventListener('click', function (e) { e.preventDefault(); e.stopPropagation(); goPlaylist(dir); });
        return b;
      };

      var drawPlaylistPanel = function () {
        var panel = document.getElementById(YT_PANEL);
        var style = document.getElementById(YT_PANEL + '-style');
        if (!playlist || !document.body) {
          if (panel) panel.remove();
          if (style) style.remove();
          return;
        }
        if (!style && document.documentElement) {
          style = document.createElement('style');
          style.id = YT_PANEL + '-style';
          style.textContent = '#navigation-button-up, #navigation-button-down { display: none !important; }';
          document.documentElement.appendChild(style);
        }
        if (!panel) {
          panel = document.createElement('div');
          panel.id = YT_PANEL;
          Object.assign(panel.style, {
            position: 'fixed', right: '24px', top: '50%', transform: 'translateY(-50%)', zIndex: '2147483000',
            display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '10px',
            font: '400 13px Roboto, Arial, sans-serif', color: 'var(--yt-spec-text-primary, #f1f1f1)',
            textAlign: 'center', maxWidth: '120px'
          });
          var title = document.createElement('div');
          title.dataset.title = '';
          Object.assign(title.style, {
            fontWeight: '500', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', maxWidth: '120px'
          });
          var pos = document.createElement('button');
          pos.type = 'button';
          pos.dataset.pos = '';
          pos.title = 'Go to a number in this folder';
          Object.assign(pos.style, {
            border: '0', background: 'transparent', color: 'inherit', font: 'inherit', cursor: 'text', padding: '4px 6px'
          });
          pos.addEventListener('click', function (e) {
            e.preventDefault();
            e.stopPropagation();
            if (!playlist) return;
            var input = document.createElement('input');
            input.type = 'number';
            input.min = '1';
            input.max = String(playlist.count);
            input.value = String(playlist.index + 1);
            Object.assign(input.style, {
              width: '64px', textAlign: 'center', font: 'inherit', color: 'inherit', borderRadius: '8px',
              border: '1px solid rgba(255,255,255,0.3)', background: 'rgba(0,0,0,0.4)', padding: '4px'
            });
            var done = false;
            var finish = function (jump) {
              if (done) return;
              done = true;
              var n = Math.round(Number(input.value));
              input.replaceWith(pos);
              if (jump && n >= 1 && n <= playlist.count && n - 1 !== playlist.index) goPlaylist(0, n - 1);
            };
            input.addEventListener('keydown', function (ev) {
              ev.stopPropagation();
              if (ev.key === 'Enter') finish(true);
              else if (ev.key === 'Escape') finish(false);
            });
            input.addEventListener('blur', function () { finish(false); });
            pos.replaceWith(input);
            input.focus();
            input.select();
          });
          panel.appendChild(title);
          panel.appendChild(roundPlaylistBtn('▲', 'Previous in this folder', -1));
          panel.appendChild(pos);
          panel.appendChild(roundPlaylistBtn('▼', 'Next in this folder', 1));
          document.body.appendChild(panel);
        }
        panel.querySelector('[data-title]').textContent = '📥 ' + (playlist.title || 'TabPaladin');
        var posEl = panel.querySelector('[data-pos]');
        if (posEl) posEl.textContent = (playlist.index + 1) + ' / ' + playlist.count;
        var up = panel.querySelector('[data-dir="-1"]');
        var down = panel.querySelector('[data-dir="1"]');
        up.disabled = playlist.index === 0;
        down.disabled = playlist.index === playlist.count - 1;
        up.style.opacity = up.disabled ? '0.4' : '1';
        down.style.opacity = down.disabled ? '0.4' : '1';
      };

      var goPlaylist = function (dir, to) {
        if (!playlist || ytTurning) return;
        ytTurning = true;
        askPlaylist(to != null ? { op: 'go', to: to } : { op: 'go', dir: dir }).then(function (reply) {
          if (reply && reply.ok && reply.url) {
            location.assign(reply.url);
            return;
          }
          ytTurning = false;
        });
      };

      var checkPlaylist = function () {
        askPlaylist({ op: 'get' }).then(function (reply) {
          playlist = reply && reply.ok && reply.playlist ? reply.playlist : null;
          ytTurning = false;
          drawPlaylistPanel();
        });
      };

      window.__tpYouTubeRefresh = function () {
        schedulePlace();
        checkPlaylist();
      };

      var isTyping = function (t) {
        return t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName));
      };
      var onShorts = function () { return location.pathname.indexOf('/shorts/') === 0; };
      window.addEventListener('keydown', function (e) {
        if (!playlist || isTyping(e.target) || e.altKey || e.ctrlKey || e.metaKey) return;
        var dir = onShorts()
          ? (e.key === 'ArrowDown' || e.key === 'PageDown' ? 1 : (e.key === 'ArrowUp' || e.key === 'PageUp' ? -1 : 0))
          : (e.shiftKey && (e.key === 'N' || e.key === 'n') ? 1 : (e.shiftKey && (e.key === 'P' || e.key === 'p') ? -1 : 0));
        if (!dir) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        goPlaylist(dir);
      }, true);
      window.addEventListener('wheel', function (e) {
        if (!playlist || !onShorts() || e.ctrlKey) return;
        if (e.target && e.target.closest && e.target.closest('ytd-engagement-panel-section-list-renderer, tp-yt-iron-dropdown, #' + YT_PANEL)) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        var now = Date.now();
        if (now - ytWheelAt > 300) ytWheelSum = 0;
        ytWheelAt = now;
        ytWheelSum += e.deltaY;
        if (Math.abs(ytWheelSum) >= 60) {
          var dir = ytWheelSum > 0 ? 1 : -1;
          ytWheelSum = 0;
          goPlaylist(dir);
        }
      }, { capture: true, passive: false });
      document.addEventListener('ended', function (e) {
        if (playlist && e.target && e.target.tagName === 'VIDEO' && location.pathname === '/watch') goPlaylist(1);
      }, true);
      document.addEventListener('yt-navigate-finish', checkPlaylist);
      whenRootReady(checkPlaylist);
    }
  } catch (_) {}

  // 2. TabPaladin Feed for X & Instagram Folders
  try {
    var isFeedSite = /^(www\.|mobile\.)?(x\.com|twitter\.com|instagram\.com)$/i.test(location.hostname);
    if (isFeedSite && !window.__tpFeedMounted) {
      window.__tpFeedMounted = true;
      var FEED_PANEL = 'tp-feed-panel';
      var feed = null;
      var feedTurning = false;
      var lastFeedHref = '';
      var onReel = function () {
        return /(^|\.)instagram\.com$/i.test(location.hostname) && /^\/(?:[^/]+\/)?reels?\//.test(location.pathname);
      };
      var askFeed = function (msg) {
        return invoke('tp_feed_msg', {
          op: msg.op,
          url: location.href,
          dir: msg.dir != null ? msg.dir : null,
          to: msg.to != null ? msg.to : null
        }).catch(function () { return null; });
      };
      var drawFeed = function () {
        var panel = document.getElementById(FEED_PANEL);
        if (!feed || !document.body) {
          if (panel) panel.remove();
          return;
        }
        if (!panel) {
          panel = document.createElement('div');
          panel.id = FEED_PANEL;
          Object.assign(panel.style, {
            position: 'fixed', right: '20px', top: '50%', transform: 'translateY(-50%)', zIndex: '2147483000',
            display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '8px',
            font: '500 13px system-ui, sans-serif', color: '#fff', textAlign: 'center',
            textShadow: '0 1px 3px rgba(0,0,0,0.8)'
          });
          var title = document.createElement('div');
          title.dataset.title = '';
          Object.assign(title.style, { maxWidth: '120px', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' });
          var mkBtn = function (txt, tip, d) {
            var b = document.createElement('button');
            b.type = 'button';
            b.textContent = txt;
            b.title = tip;
            b.dataset.dir = String(d);
            Object.assign(b.style, {
              width: '48px', height: '48px', borderRadius: '50%', border: '1px solid rgba(127,127,127,0.35)',
              cursor: 'pointer', fontSize: '20px', color: '#fff', background: 'rgba(30,30,30,0.85)',
              boxShadow: '0 2px 10px rgba(0,0,0,0.35)'
            });
            b.addEventListener('click', function (ev) { ev.preventDefault(); ev.stopPropagation(); goFeed(d); });
            return b;
          };
          var pos = document.createElement('button');
          pos.type = 'button';
          pos.dataset.pos = '';
          pos.title = 'Go to a number in this folder';
          Object.assign(pos.style, {
            border: '0', borderRadius: '8px', background: 'rgba(30,30,30,0.85)', color: '#fff',
            font: 'inherit', cursor: 'text', padding: '4px 8px'
          });
          pos.addEventListener('click', function (ev) {
            ev.preventDefault();
            ev.stopPropagation();
            if (!feed) return;
            var input = document.createElement('input');
            input.type = 'number';
            input.min = '1';
            input.max = String(feed.count);
            input.value = String(feed.index + 1);
            Object.assign(input.style, {
              width: '64px', textAlign: 'center', font: 'inherit', color: '#fff', borderRadius: '8px',
              border: '1px solid rgba(255,255,255,0.4)', background: 'rgba(0,0,0,0.75)', padding: '4px'
            });
            var done = false;
            var finish = function (jump) {
              if (done) return;
              done = true;
              var n = Math.round(Number(input.value));
              input.replaceWith(pos);
              if (jump && n >= 1 && n <= feed.count && n - 1 !== feed.index) goFeed(0, n - 1);
            };
            input.addEventListener('keydown', function (ke) {
              ke.stopPropagation();
              if (ke.key === 'Enter') finish(true);
              else if (ke.key === 'Escape') finish(false);
            });
            input.addEventListener('blur', function () { finish(false); });
            pos.replaceWith(input);
            input.focus();
            input.select();
          });
          panel.appendChild(title);
          panel.appendChild(mkBtn('▲', 'Previous in this folder (K)', -1));
          panel.appendChild(pos);
          panel.appendChild(mkBtn('▼', 'Next in this folder (J)', 1));
          document.body.appendChild(panel);
        }
        panel.querySelector('[data-title]').textContent = '📥 ' + (feed.title || 'TabPaladin');
        var posEl = panel.querySelector('[data-pos]');
        if (posEl) posEl.textContent = (feed.index + 1) + ' / ' + feed.count;
        var up = panel.querySelector('[data-dir="-1"]');
        var down = panel.querySelector('[data-dir="1"]');
        up.disabled = feed.index === 0;
        down.disabled = feed.index === feed.count - 1;
        up.style.opacity = up.disabled ? '0.4' : '1';
        down.style.opacity = down.disabled ? '0.4' : '1';
      };
      var goFeed = function (dir, to) {
        if (!feed || feedTurning) return;
        feedTurning = true;
        askFeed(to != null ? { op: 'go', to: to } : { op: 'go', dir: dir }).then(function (reply) {
          if (reply && reply.ok && reply.url) {
            location.assign(reply.url);
            return;
          }
          feedTurning = false;
        });
      };
      var checkFeed = function () {
        lastFeedHref = location.href;
        var was = feed;
        askFeed({ op: 'get' }).then(function (reply) {
          feed = reply && reply.ok && reply.feed ? reply.feed : null;
          feedTurning = false;
          if (!feed && was && onReel()) {
            feed = was;
            feedTurning = true;
            askFeed({ op: 'go', to: was.index + 1 }).then(function (next) {
              if (next && next.url) { location.assign(next.url); return; }
              askFeed({ op: 'go', to: was.index }).then(function (curr) {
                if (curr && curr.url) { location.assign(curr.url); return; }
                feed = null;
                feedTurning = false;
                drawFeed();
              });
            });
            return;
          }
          drawFeed();
        });
      };
      var feedWheelSum = 0;
      var feedWheelAt = 0;
      window.addEventListener('wheel', function (e) {
        if (!feed || !onReel() || e.ctrlKey) return;
        if (e.target && e.target.closest && e.target.closest('[role="dialog"], #' + FEED_PANEL)) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        var now = Date.now();
        if (now - feedWheelAt > 300) feedWheelSum = 0;
        feedWheelAt = now;
        feedWheelSum += e.deltaY;
        if (Math.abs(feedWheelSum) >= 60) {
          var dir = feedWheelSum > 0 ? 1 : -1;
          feedWheelSum = 0;
          goFeed(dir);
        }
      }, { capture: true, passive: false });
      var feedTyping = function (t) {
        return t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || (t.closest && t.closest('[contenteditable="true"], [role="textbox"]')));
      };
      window.addEventListener('keydown', function (e) {
        if (!feed || feedTyping(e.target) || e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return;
        var reel = onReel();
        var dir = (e.key === 'j' || e.key === 'J' || (reel && (e.key === 'ArrowDown' || e.key === 'PageDown'))) ? 1
          : ((e.key === 'k' || e.key === 'K' || (reel && (e.key === 'ArrowUp' || e.key === 'PageUp'))) ? -1 : 0);
        if (!dir) return;
        e.preventDefault();
        e.stopImmediatePropagation();
        goFeed(dir);
      }, true);
      setInterval(function () { if (location.href !== lastFeedHref) checkFeed(); }, 700);
      whenRootReady(checkFeed);
    }
  } catch (_) {}

  // 3. TabPaladin Fullscreen Video Scroll-to-Seek
  try {
    if (!window.__tpVideoSeekMounted && (location.protocol === 'http:' || location.protocol === 'https:')) {
      window.__tpVideoSeekMounted = true;
      var lastScrollTime = 0;
      var scrollAccum = 0;
      var getFullscreenVideo = function () {
        var fs = document.fullscreenElement || document.webkitFullscreenElement;
        if (!fs) return null;
        if (fs.tagName === 'VIDEO') return fs;
        var v = fs.querySelector('video');
        if (v) return v;
        var all = document.querySelectorAll('video');
        for (var i = 0; i < all.length; i++) {
          if (!all[i].paused && all[i].readyState >= 2) return all[i];
        }
        return null;
      };
      var showSeekHud = function (delta) {
        var prev = document.getElementById('tp-seek-feedback');
        if (prev) prev.remove();
        var div = document.createElement('div');
        div.id = 'tp-seek-feedback';
        div.textContent = (delta > 0 ? '+' : '') + delta + 's';
        div.style.cssText = 'position:fixed;top:50%;left:50%;transform:translate(-50%,-50%);background:rgba(0,0,0,0.72);color:#fff;padding:16px 32px;border-radius:10px;font:700 28px sans-serif;z-index:2147483647;pointer-events:none;transition:opacity 0.6s ease;';
        if (document.body) document.body.appendChild(div);
        setTimeout(function () { div.style.opacity = '0'; }, 120);
        setTimeout(function () { div.remove(); }, 750);
      };
      document.addEventListener('wheel', function (e) {
        var video = getFullscreenVideo();
        if (!video || !Number.isFinite(video.duration)) return;
        e.preventDefault();
        e.stopPropagation();
        var now = Date.now();
        scrollAccum = (now - lastScrollTime < 150) ? (scrollAccum + e.deltaY) : e.deltaY;
        lastScrollTime = now;
        var absD = Math.abs(scrollAccum);
        var secs = absD < 50 ? 3 : (absD < 150 ? 10 : 30);
        var delta = scrollAccum > 0 ? secs : -secs;
        video.currentTime = Math.max(0, Math.min(video.duration, video.currentTime + delta));
        scrollAccum = 0;
        showSeekHud(delta);
      }, { passive: false, capture: true });
    }
  } catch (_) {}
})();
