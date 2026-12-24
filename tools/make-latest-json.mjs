// Writes latest.json, the file installed copies read to find an update, next to the signed
// installer of the last `npm run build:public`. Upload both to the GitHub release.
//   node tools/make-latest-json.mjs
// The notes shown in Vesper are RELEASE_NOTES.md: rewrite it for each release, and give the
// same file to the GitHub release (gh release create ... --notes-file RELEASE_NOTES.md).
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const { version } = JSON.parse(fs.readFileSync(path.join(root, 'src-tauri', 'tauri.conf.json'), 'utf8'));
const dir = path.join(root, 'src-tauri', 'target-public', 'release', 'bundle', 'nsis');
const name = `Vesper_${version}_x64-setup.exe`;
const signature = fs.readFileSync(path.join(dir, `${name}.sig`), 'utf8').trim();
const out = path.join(dir, 'latest.json');
fs.writeFileSync(out, JSON.stringify({
  version,
  notes: fs.readFileSync(path.join(root, 'RELEASE_NOTES.md'), 'utf8').trim(),
  pub_date: new Date().toISOString(),
  platforms: {
    'windows-x86_64': { signature, url: `https://github.com/AlexBelguim/vesper/releases/download/v${version}/${name}` },
  },
}, null, 2) + '\n');
console.log(out);
