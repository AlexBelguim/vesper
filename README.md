# Vesper

A desktop browser for Windows, built with Tauri v2 on WebView2.

- **Split views**: any number of panes in rows and columns, with locks, same-size tools and layouts you can save and reuse.
- **Tab groups and site stacks**, with tabs that are unloaded when idle.
- **TabPaladin built in**: bookmarks, notes and workflows (saved groups of tabs, with their split layout), kept on your computer only.
- **Video**: an mpv player with HDR, a downloader (yt-dlp, ffmpeg) and a live-stream recorder.
- **Ad and popup blocking**, a **Bitwarden** vault panel, and **history**.

## Building

Needs Node.js, Rust and the Tauri v2 prerequisites for Windows.

```
npm install
npm run setup-lib        # fetches the mpv library into src-tauri/lib
npm run build:public     # the installer ends up in src-tauri/target-public/release/bundle
```

`build:public` copies yt-dlp and ffmpeg from the building PC into the installer
(see `tools/sync-media-tools.mjs` for where it looks and how to point it
elsewhere) and writes the license notices that go with them.

`npm run tauri:dev` runs it from source.

## License

Vesper is under the GNU General Public License, version 3: see `LICENSE` and
`COPYING.md`. The TabPaladin web app in `src-tauri/tabpaladin-web` is under the
GNU Affero General Public License, version 3. The installer also carries
ffmpeg, yt-dlp and mpv under their own licenses, listed in the installed
`licenses` folder.
