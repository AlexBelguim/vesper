// Checks ui/media_rank.js: which detected video is on screen, and which are ads.
//   node --test tools/test-media-rank.mjs
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import test from 'node:test';

const { rankMedia, bestMatch } = createRequire(import.meta.url)('../ui/media_rank.js');
const MB = 1024 * 1024;

const item = (id, extra) => ({
  id, url: `https://cdn.example.com/${id}.mp4`, mediaKind: 'video', variants: [], headers: {},
  isLive: false, isMaster: false, sizeBytes: null, durationSecs: null, detectedAtMs: 1, ...extra,
});
const video = (extra) => ({
  src: '', sources: [], duration: null, live: false, width: 0, height: 0, area: 0,
  playing: false, frame: 'https://site.example.com', ...extra,
});
const ids = (rows) => rows.map((r) => r.m.id);

test('the video on screen comes first and short clips are folded', () => {
  const movie = item('movie', { sizeBytes: 700 * MB });
  const preroll = item('clip', { sizeBytes: 2 * MB });
  const list = [preroll, movie];
  const out = rankMedia(list, [
    video({ src: movie.url, duration: 5400, area: 400000, playing: true }),
    video({ src: preroll.url, duration: 15, area: 30000, playing: true }),
  ]);
  assert.deepEqual(ids(out.shown), ['movie']);
  assert.deepEqual(ids(out.ads), ['clip']);
  assert.equal(out.shown[0].onScreen, true);
});

test('a preroll playing in the big player is still folded', () => {
  const stream = item('stream', { mediaKind: 'hls', url: 'https://cdn.example.com/v.m3u8', durationSecs: 3000 });
  const preroll = item('pre');
  const out = rankMedia([preroll, stream], [video({ src: preroll.url, duration: 20, area: 500000, playing: true })]);
  assert.deepEqual(ids(out.shown), ['stream']);
  assert.equal(out.ads[0].why, 'short (0:20)');
});

test('a blob player is matched by length', () => {
  const movie = item('movie', { mediaKind: 'hls', url: 'https://cdn.example.com/a.m3u8', durationSecs: 1800 });
  const other = item('other', { mediaKind: 'hls', url: 'https://cdn.example.com/b.m3u8', durationSecs: 240 });
  const found = bestMatch(video({ src: 'blob:https://site.example.com/1', duration: 1801 }), [other, movie]);
  assert.equal(found.m.id, 'movie');
  assert.equal(found.sure, true);
});

test('a blob player with nothing to go by takes the stream of its frame', () => {
  const mine = item('mine', { mediaKind: 'hls', url: 'https://a.example.com/x.m3u8', headers: { Referer: 'https://player.example.com/' } });
  const theirs = item('theirs', { mediaKind: 'hls', url: 'https://b.example.com/y.m3u8', headers: { referer: 'https://ads.example.net/' } });
  const found = bestMatch(video({ src: 'blob:x', frame: 'https://player.example.com' }), [theirs, mine]);
  assert.equal(found.m.id, 'mine');
});

test('a stream of the wrong length is not taken', () => {
  const clip = item('clip', { mediaKind: 'hls', url: 'https://cdn.example.com/c.m3u8', durationSecs: 30 });
  assert.equal(bestMatch(video({ src: 'blob:x', duration: 900 }), [clip]), null);
});

test('ad addresses are folded, unless that would leave nothing', () => {
  const ad = item('a', { url: 'https://cdn.example.com/ads/spot.mp4' });
  const real = item('b');
  assert.deepEqual(ids(rankMedia([ad, real], []).ads), ['a']);
  assert.deepEqual(ids(rankMedia([ad], []).shown), ['a']);
});

test('a short video with nothing longer beside it stays', () => {
  const out = rankMedia([item('one'), item('two')], [video({ src: item('one').url, duration: 30, area: 1000, playing: true })]);
  assert.equal(out.ads.length, 0);
});

test('the picked one is shown first even when it looks like an ad', () => {
  const movie = item('movie', { sizeBytes: 700 * MB });
  const small = item('small', { sizeBytes: 1 * MB });
  const out = rankMedia([movie, small], [], 'small');
  assert.deepEqual(ids(out.shown), ['small', 'movie']);
});

test('a small muted autoplaying video beside the player is folded, a paused second video is not', () => {
  const movie = item('movie', { sizeBytes: 700 * MB, durationSecs: 5400 });
  const side = item('side', { sizeBytes: 30 * MB });
  const second = item('second', { sizeBytes: 30 * MB });
  const out = rankMedia([side, second, movie], [
    video({ src: movie.url, duration: 5400, area: 400000, playing: true }),
    video({ src: side.url, duration: 300, area: 20000, playing: true, muted: true }),
    video({ src: second.url, duration: 300, area: 20000 }),
  ]);
  assert.deepEqual(ids(out.shown), ['movie', 'second']);
  assert.equal(out.ads[0].why, 'small muted video');
});
