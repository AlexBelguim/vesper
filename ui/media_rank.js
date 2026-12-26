// Which of the detected videos is the one on the page, and which are probably ads.
// No DOM in here: tools/test-media-rank.mjs runs it with node.
(function (root) {
  'use strict';

  const AD_PATH = /(^|[/._-])(vast|vpaid|preroll|midroll|postroll|adserver|advert|adverts|advertising|ads|ad|banner)([/._-]|$)/i;
  const AD_HOSTS = [
    'doubleclick.net', 'googlesyndication.com', 'exoclick.com', 'exosrv.com', 'magsrv.com', 'trafficjunky.net',
    'trafficfactory.biz', 'tsyndicate.com', 'adnxs.com', 'popads.net', 'juicyads.com', 'adtng.com',
  ];
  const MB = 1024 * 1024;

  const norm = (u) => {
    try {
      const x = new URL(u);
      x.hash = '';
      return x.href;
    } catch (_) {
      return u || '';
    }
  };

  const isStream = (m) => m.mediaKind === 'hls' || m.mediaKind === 'dash';

  const addresses = (m) => [m.url, ...(m.variants || []).flatMap((v) => [v.url, v.audioUrl])]
    .filter(Boolean)
    .map(norm);

  const refererOrigin = (m) => {
    const key = Object.keys(m.headers || {}).find((k) => k.toLowerCase() === 'referer');
    try {
      return key ? new URL(m.headers[key]).origin : '';
    } catch (_) {
      return '';
    }
  };

  // How well a detected item fits a <video> on the page; 0 means it isn't that one.
  function score(video, m) {
    const known = addresses(m);
    if ([video.src, ...(video.sources || [])].filter(Boolean).some((u) => known.includes(norm(u)))) return 100;
    // A player that feeds the video itself hides the address: go by length, size and frame.
    if (video.src && !/^(blob|mediasource):/i.test(video.src)) return 0;
    if (m.mediaKind === 'audio') return 0;
    let points = isStream(m) ? 10 : 1;
    if (video.duration && m.durationSecs) {
      if (Math.abs(video.duration - m.durationSecs) > Math.max(2, 0.02 * video.duration)) return 0;
      points += 50;
    }
    if (video.live) {
      if (m.durationSecs && !m.isLive) return 0;
      if (m.isLive) points += 30;
    }
    if (video.height && (m.variants || []).some((v) => v.height === video.height)) points += 20;
    if (video.frame && refererOrigin(m) === video.frame) points += 15;
    return points;
  }

  // The detected item behind a video, with how sure we are of it.
  function bestMatch(video, candidates) {
    const scored = candidates
      .map((m) => ({ m, points: score(video, m) }))
      .filter((x) => x.points > 0)
      .sort((a, b) => b.points - a.points || (b.m.detectedAtMs || 0) - (a.m.detectedAtMs || 0));
    if (!scored.length) return null;
    const alone = scored.length === 1 || scored[0].points > scored[1].points;
    return { m: scored[0].m, points: scored[0].points, sure: scored[0].points >= 50 || alone };
  }

  const adAddress = (url) => {
    try {
      const u = new URL(url);
      return AD_HOSTS.some((h) => u.hostname === h || u.hostname.endsWith('.' + h)) || AD_PATH.test(u.pathname);
    } catch (_) {
      return false;
    }
  };

  const clock = (secs) => `${Math.floor(secs / 60)}:${String(Math.floor(secs % 60)).padStart(2, '0')}`;

  // Sort the detected items, the video on screen first, and set the likely ads apart.
  // Returns { shown: [{ m, onScreen, duration }], ads: [{ m, why, duration }] }.
  function rankMedia(candidates, videos, pickedId) {
    const seen = new Map();
    for (const video of videos || []) {
      const match = bestMatch(video, candidates);
      if (!match) continue;
      const at = seen.get(match.m.id) || { area: 0, playing: false, muted: true, duration: null };
      at.area = Math.max(at.area, video.area || 0);
      at.playing = at.playing || Boolean(video.playing);
      at.muted = at.muted && Boolean(video.muted);
      at.duration = at.duration || video.duration || null;
      seen.set(match.m.id, at);
    }
    const weight = (m) => {
      const at = seen.get(m.id);
      return at ? at.area * (at.playing ? 2 : 1) : 0;
    };
    const duration = (m) => m.durationSecs || (seen.get(m.id) || {}).duration || null;
    const longest = Math.max(0, ...candidates.map((m) => duration(m) || 0));
    const largestArea = Math.max(0, ...[...seen.values()].map((at) => at.area));
    const largestFile = Math.max(0, ...candidates.filter((m) => m.mediaKind === 'video').map((m) => m.sizeBytes || 0));
    const top = candidates.filter((m) => weight(m) > 0).sort((a, b) => weight(b) - weight(a))[0] || null;

    const whyAd = (m) => {
      if (m.id === pickedId) return '';
      if (adAddress(m.url)) return 'ad address';
      if (m.isLive) return '';
      const secs = duration(m);
      if (secs && secs < 61 && longest >= Math.max(90, 3 * secs)) return `short (${clock(secs)})`;
      if (top && m.id === top.id) return '';
      if (m.mediaKind === 'video' && m.sizeBytes && m.sizeBytes < 4 * MB && largestFile > 20 * MB) return 'small file';
      const at = seen.get(m.id);
      // A side video that starts by itself, silent: a second video someone would watch isn't that.
      if (at && at.playing && at.muted && at.area > 0 && at.area < 0.25 * largestArea) return 'small muted video';
      return '';
    };

    let rows = candidates.map((m) => ({ m, why: whyAd(m), duration: duration(m), onScreen: false }));
    // Never fold everything away: with nothing else to compare with, nothing is an ad.
    if (rows.length && rows.every((r) => r.why)) rows = rows.map((r) => ({ ...r, why: '' }));
    const order = (a, b) => (b.m.id === pickedId) - (a.m.id === pickedId)
      || weight(b.m) - weight(a.m)
      || (b.duration || 0) - (a.duration || 0)
      || Boolean(b.m.isMaster) - Boolean(a.m.isMaster)
      || (b.m.sizeBytes || 0) - (a.m.sizeBytes || 0);
    const shown = rows.filter((r) => !r.why).sort(order);
    const onScreen = shown.filter((r) => weight(r.m) > 0).sort((a, b) => weight(b.m) - weight(a.m))[0];
    if (onScreen) onScreen.onScreen = true;
    return { shown, ads: rows.filter((r) => r.why).sort(order) };
  }

  const api = { rankMedia, bestMatch };
  if (typeof module !== 'undefined' && module.exports) module.exports = api;
  else root.mediaRank = api;
})(typeof window === 'undefined' ? globalThis : window);
