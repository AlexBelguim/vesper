// Builds the edition for everyone into its own target folder
// (src-tauri/target-public), with the paths of this PC taken out of it.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const run = (cmd, args, env = {}) => {
  const r = spawnSync(cmd, args, { cwd: root, stdio: 'inherit', shell: true, env: { ...process.env, ...env } });
  if (r.status !== 0) process.exit(r.status || 1);
};
run('node', ['tools/sync-tabpaladin-web.mjs']);
run('node', ['tools/sync-media-tools.mjs']);
// Releases carry a signature the installed copies check before they update. The private key is
// not in the repository; without it (someone else building) the installer is simply unsigned.
const key = path.join(os.homedir(), '.tauri', 'vesper-updater.key');
const sign = fs.existsSync(key);
run('npx', ['tauri', 'build', ...(sign ? ['--config', 'src-tauri/tauri.signed.conf.json'] : [])], {
  ...(sign ? { TAURI_SIGNING_PRIVATE_KEY: fs.readFileSync(key, 'utf8'), TAURI_SIGNING_PRIVATE_KEY_PASSWORD: '' } : {}),
  CARGO_TARGET_DIR: path.join(root, 'src-tauri', 'target-public'),
  // Error messages inside the program name source files by their path on the
  // PC that built it: the user folder and the project folder are taken out.
  RUSTFLAGS: `--remap-path-prefix=${os.homedir()}=~ --remap-path-prefix=${path.resolve(root)}=vesper`,
});
