// Puts yt-dlp and ffmpeg into src-tauri/tools and writes the notices for
// everything the public installer carries into src-tauri/licenses.
//
// Nothing is downloaded: the copies come from this PC.
//   VESPER_YTDLP       yt-dlp.exe      (default: the one Vesper's own "Install yt-dlp" button fetched)
//   VESPER_FFMPEG_DIR  an ffmpeg build folder with bin/ffmpeg.exe, LICENSE and README.txt
//                      (default: the newest Gyan.FFmpeg package installed with winget)
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const toolsDir = path.join(root, 'src-tauri', 'tools');
const licDir = path.join(root, 'src-tauri', 'licenses');
const die = (m) => { console.error('[media-tools] ' + m); process.exit(1); };

const ytdlp = process.env.VESPER_YTDLP || path.join(process.env.APPDATA || '', 'app.vesper.browser', 'bin', 'yt-dlp.exe');
if (!fs.existsSync(ytdlp)) die(`yt-dlp.exe not found at ${ytdlp} (set VESPER_YTDLP)`);

let ffDir = process.env.VESPER_FFMPEG_DIR;
if (!ffDir) {
  const pk = path.join(os.homedir(), 'AppData', 'Local', 'Microsoft', 'WinGet', 'Packages');
  const hits = [];
  for (const p of fs.existsSync(pk) ? fs.readdirSync(pk) : []) {
    if (!/^Gyan\.FFmpeg/i.test(p)) continue;
    for (const b of fs.readdirSync(path.join(pk, p))) {
      const d = path.join(pk, p, b);
      if (fs.existsSync(path.join(d, 'bin', 'ffmpeg.exe'))) hits.push(d);
    }
  }
  ffDir = hits.sort().pop();
}
if (!ffDir || !fs.existsSync(path.join(ffDir, 'bin', 'ffmpeg.exe'))) die('no ffmpeg build found (set VESPER_FFMPEG_DIR)');
for (const f of ['LICENSE', 'README.txt']) if (!fs.existsSync(path.join(ffDir, f))) die(`${ffDir} has no ${f}: its license must travel with it`);

const sameFile = (a, b) => fs.existsSync(b) && fs.statSync(a).size === fs.statSync(b).size && fs.statSync(a).mtimeMs <= fs.statSync(b).mtimeMs;
const put = (from, to) => { if (!sameFile(from, to)) fs.copyFileSync(from, to); };
fs.mkdirSync(toolsDir, { recursive: true });
fs.rmSync(licDir, { recursive: true, force: true });
fs.mkdirSync(licDir, { recursive: true });
put(ytdlp, path.join(toolsDir, 'yt-dlp.exe'));
put(path.join(ffDir, 'bin', 'ffmpeg.exe'), path.join(toolsDir, 'ffmpeg.exe'));
fs.copyFileSync(path.join(ffDir, 'LICENSE'), path.join(licDir, 'ffmpeg-LICENSE.txt'));
fs.copyFileSync(path.join(ffDir, 'README.txt'), path.join(licDir, 'ffmpeg-README.txt'));
const tp = path.join(root, 'src-tauri', 'tabpaladin-web', 'LICENSE.txt');
if (fs.existsSync(tp)) fs.copyFileSync(tp, path.join(licDir, 'TabPaladin-LICENSE.txt'));
const mpvLic = path.join(root, 'node_modules', 'tauri-plugin-libmpv-api', 'LICENSE');
if (fs.existsSync(mpvLic)) fs.copyFileSync(mpvLic, path.join(licDir, 'tauri-plugin-libmpv-LICENSE.txt'));

// Vesper's own license, beside the others.
const own = path.join(root, 'LICENSE');
if (!fs.existsSync(own)) die('LICENSE (Vesper\'s own, GPL v3) is missing from the project folder');
fs.copyFileSync(own, path.join(licDir, 'Vesper-LICENSE.txt'));
// Where the source code of this very build can be had: GPL v3 asks for it.
const sourceUrl = (process.env.VESPER_SOURCE_URL || '').trim();
if (!sourceUrl) console.warn('[media-tools] VESPER_SOURCE_URL is not set: the notices say the source is available from the publisher on request');

const ytVersion = execFileSync(path.join(toolsDir, 'yt-dlp.exe'), ['--version'], { encoding: 'utf8' }).trim();
const ffReadme = fs.readFileSync(path.join(ffDir, 'README.txt'), 'utf8');
const ffVersion = (ffReadme.match(/^Version:\s*(.+)$/m) || [])[1] || 'unknown';
const ffSource = (ffReadme.match(/^Source Code:\s*(.+)$/m) || [])[1] || 'https://github.com/FFmpeg/FFmpeg';
const ffLicense = (ffReadme.match(/^License:\s*(.+)$/m) || [])[1] || 'see ffmpeg-LICENSE.txt';

// The Rust libraries compiled into Vesper, from Cargo's own record.
let crates = [];
try {
  const meta = JSON.parse(execFileSync('cargo', ['metadata', '--format-version', '1', '--filter-platform', 'x86_64-pc-windows-msvc', '--manifest-path', path.join(root, 'src-tauri', 'Cargo.toml')], { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 }));
  crates = meta.packages.filter((p) => p.source).map((p) => `${p.name} ${p.version} — ${p.license || 'see its repository'}${p.repository ? ' — ' + p.repository : ''}`).sort();
} catch (e) {
  console.warn('[media-tools] cargo metadata failed; the library list is left out: ' + e.message);
}

const notices = `Vesper — what comes with it, and under which terms
=====================================================

Vesper itself
  Copyright (C) 2026 the Vesper authors
  License:  GNU General Public License version 3 (Vesper-LICENSE.txt).
            Vesper comes with no warranty, to the extent the law allows.
  Source:   ${sourceUrl || 'available from whoever gave you this copy of Vesper, on request, for at least three years'}

Vesper's installer also carries these separate programs and libraries. Each
keeps its own license; the full texts are in this folder where one is named.

ffmpeg ${ffVersion}
  Used for: downloading and recording video.
  License:  ${ffLicense} (ffmpeg-LICENSE.txt). Build details: ffmpeg-README.txt
  Build:    https://www.gyan.dev/ffmpeg/builds/
  Source:   ${ffSource}
  File:     tools\\ffmpeg.exe, unchanged.

yt-dlp ${ytVersion}
  Used for: finding and downloading video from web pages.
  License:  The Unlicense (public domain). The program file also contains
            other projects; their licenses are listed at
            https://github.com/yt-dlp/yt-dlp/blob/master/THIRD_PARTY_LICENSES.txt
  Source:   https://github.com/yt-dlp/yt-dlp
  File:     tools\\yt-dlp.exe, the official release file, unchanged.

mpv (libmpv)
  Used for: the video player.
  License:  GPL version 2 or later (https://github.com/mpv-player/mpv/blob/master/LICENSE.GPL)
  Build:    https://github.com/zhongfly/mpv-winbuild
  Source:   https://github.com/mpv-player/mpv
  File:     lib\\libmpv-2.dll, unchanged.

libmpv-wrapper and tauri-plugin-libmpv
  License:  tauri-plugin-libmpv-LICENSE.txt
  Source:   https://github.com/nini22P/libmpv-wrapper, https://github.com/nini22P/tauri-plugin-libmpv
  File:     lib\\libmpv-wrapper.dll, unchanged.

TabPaladin (the bookmarks, notes and workflows app inside Vesper)
  License:  GNU Affero General Public License version 3 (TabPaladin-LICENSE.txt)
  Files:    tabpaladin-web\\

Microsoft Edge WebView2
  Vesper shows web pages with the WebView2 runtime that is part of Windows
  (the installer adds it when it is missing). It is Microsoft's, under
  Microsoft's terms.

Rust libraries compiled into vesper.exe
---------------------------------------
name, version — license — source

${crates.join('\n')}
`;
fs.writeFileSync(path.join(licDir, 'THIRD-PARTY-NOTICES.txt'), notices.replace(/\n/g, '\r\n'));
const mb = (f) => (fs.statSync(path.join(toolsDir, f)).size / 1048576).toFixed(0) + ' MB';
console.log(`[media-tools] yt-dlp ${ytVersion} (${mb('yt-dlp.exe')}), ffmpeg ${ffVersion} (${mb('ffmpeg.exe')}), ${crates.length} libraries listed`);
