<p align="center"><img src="docs/icon.png" width="112" alt="Vesper's icon"></p>
<h1 align="center">Vesper</h1>
<p align="center">A desktop browser for Windows with split views, tab groups you can put away and get back,<br>and a video downloader built in.</p>
<p align="center"><a href="https://github.com/AlexBelguim/vesper/releases/latest"><b>Download for Windows</b></a> · <a href="#what-else-is-in-it">Features</a> · <a href="#building">Build it yourself</a></p>

## Panes and layouts

Drag a tab onto a side of the page and the two share the window. Keep going for as many panes as you like, then save the layout and use it again in another group.

<a href="https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/panes-and-layouts.mp4"><img src="docs/panes-and-layouts.webp" width="100%" alt="Dragging tabs onto the sides of a page until four pages share the window"></a>

**[▶ Watch the whole video](https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/panes-and-layouts.mp4)** (1:05)

## Groups and workflows

Save a group of tabs as a workflow, close it, and open it later with the same tabs in the same layout. Workflows live in TabPaladin, the bookmarks and notes app inside Vesper, and stay on your computer.

<a href="https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/groups-and-workflows.mp4"><img src="docs/groups-and-workflows.webp" width="100%" alt="Closing a saved group and opening it again from the TabPaladin panel with the same layout"></a>

**[▶ Watch the whole video](https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/groups-and-workflows.mp4)** (0:48)

## Video downloader

The media button counts the videos on the page. Pick the best quality or only the sound, and follow the download in the side panel. Not sure which entry is the one you want? Press **Pick on page** and click the video. The video on screen is listed first, and likely ads are folded away.

<a href="https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/video-downloader.mp4"><img src="docs/video-downloader.webp" width="100%" alt="Choosing a quality in the side panel, downloading a film and playing it"></a>

**[▶ Watch the whole video](https://cdn.jsdelivr.net/gh/AlexBelguim/vesper@v0.1.0/docs/video-downloader.mp4)** (0:31)

## Mouse shortcuts

| Do this | To |
|---|---|
| Drag a tab onto a side of the page | Split the view there |
| Drag a tab onto a group | Add it to that group |
| Drag the border between two panes | Resize them |
| <kbd>Ctrl</kbd> + click a border | Make the panes equal (locked panes keep their size) |
| Right-click a border | Swap the panes, turn them, or even out their sizes |
| Middle-click a group | Close all its tabs |
| <kbd>Shift</kbd> + middle-click a site's tabs | Unfold them, or fold them back into one |

## What else is in it

- **Site stacks:** tabs from the same site fold into one.
- **Sleeping tabs:** idle tabs are unloaded to free memory.
- **File downloads:** one list with progress, pause and resume. They keep going when you close the tab.
- **Video player:** mpv, with HDR.
- **Live-stream recorder.**
- **Ad and popup blocking.**
- **Link lockers:** Linkvertise and Lootlabs pages are done for you and the link opens. A human check stays yours. Switch it off in the Shield panel.
- **Bitwarden** vault panel.
- **History** of the pages you visited.
- **Updates itself** from the releases here: an "Update" button appears in the toolbar, and one click installs it.

## Installing

Vesper is for 64-bit Windows. Get the installer from the [latest release](https://github.com/AlexBelguim/vesper/releases/latest).

The installer isn't signed, so Windows may say it protected your PC. If you trust the download, choose **More info**, then **Run anyway**. The release page lists the file's SHA-256 so you can check it first.

This is an early version. Please report what goes wrong in the [issues](https://github.com/AlexBelguim/vesper/issues).

## Building

Vesper is built with Tauri v2 on WebView2. You need Node.js, Rust and the Tauri v2 prerequisites for Windows.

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

The videos show pages from Wikipedia, Wikivoyage and Wikimedia Commons, maps ©
[OpenStreetMap contributors](https://www.openstreetmap.org/copyright), and
*Big Buck Bunny* © Blender Foundation, [CC BY 3.0](https://creativecommons.org/licenses/by/3.0/).
