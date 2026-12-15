// Builds the edition for everyone into its own target folder
// (src-tauri/target-public), with the paths of this PC taken out of it.
import { spawnSync } from 'node:child_process';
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
run('npx', ['tauri', 'build'], {
  CARGO_TARGET_DIR: path.join(root, 'src-tauri', 'target-public'),
  // Error messages inside the program name source files by their path on the
  // PC that built it: the user folder and the project folder are taken out.
  RUSTFLAGS: `--remap-path-prefix=${os.homedir()}=~ --remap-path-prefix=${path.resolve(root)}=vesper`,
});
