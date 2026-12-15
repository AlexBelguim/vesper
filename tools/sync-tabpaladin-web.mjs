// Copies the TabPaladin web app into src-tauri/tabpaladin-web, where the
// installer picks it up for the built-in (this-computer-only) TabPaladin.
// Source: the pwa folder of the TabPaladin repository (TABPALADIN_PWA, or
// F:/git/Tab/pwa). Without it, the copy already here is kept.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const src = process.env.TABPALADIN_PWA || 'F:/git/Tab/pwa';
const dest = path.join(here, '..', 'src-tauri', 'tabpaladin-web');

if (!fs.existsSync(path.join(src, 'index.html'))) {
  const have = fs.existsSync(path.join(dest, 'index.html'));
  console.log(`[tabpaladin-web] ${src} not found; ${have ? 'keeping the copy already here' : 'NO COPY HERE: the built-in TabPaladin will not start'}`);
  process.exit(have ? 0 : 1);
}
fs.rmSync(dest, { recursive: true, force: true });
let n = 0;
const copy = (from, to) => {
  fs.mkdirSync(to, { recursive: true });
  for (const e of fs.readdirSync(from, { withFileTypes: true })) {
    if (e.name.startsWith('.')) continue;
    const a = path.join(from, e.name);
    const b = path.join(to, e.name);
    if (e.isDirectory()) copy(a, b);
    else if (e.name !== 'sw.js') { fs.copyFileSync(a, b); n++; } // Vesper serves its own, empty one
  }
};
copy(src, dest);
const license = path.join(src, '..', 'LICENSE');
if (fs.existsSync(license)) fs.copyFileSync(license, path.join(dest, 'LICENSE.txt'));
console.log(`[tabpaladin-web] ${n} files from ${src}`);
