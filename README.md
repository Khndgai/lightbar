# LightBar

A light, glassy taskbar and start menu for Windows 11, written in Rust. It can replace the Windows taskbar or run next to it, and takes its colors from your wallpaper.

## Install

1. Download **[LightBar-Setup.exe](https://github.com/Khndgai/lightbar/releases/latest/download/LightBar-Setup.exe)**.
2. Open it. LightBar installs itself and starts. There is nothing else to set up.

Windows may say **"Windows protected your PC"**, because the file isn't signed with a paid certificate. If you trust it, choose **More info**, then **Run anyway**. The file is built by GitHub straight from the code here; you can see each build under [Actions](https://github.com/Khndgai/lightbar/actions).

- **Make it yours:** open the menu (Windows key) and click **Settings**: icon sizes, bar height, hiding the bar, colors, weather city, Start with Windows, and the apps on the taskbar.
- **Update:** LightBar looks for a new version twice a day and asks before installing it. You can turn that off in Settings. Your settings stay.
- **Remove it:** Settings > Apps > Installed apps > LightBar > Uninstall. The Windows taskbar comes back, as it does whenever LightBar closes.

It needs 64-bit Windows 11, and no administrator rights.

## Using it

| Action | Result |
|---|---|
| Windows key, Ctrl+Esc, or click the dots | Start menu, Tab switches category |
| Type in the menu | Finds apps (`vsc` finds Visual Studio Code), files, Windows settings and the web. Also does sums (`20% of 50`), units (`5 km in miles`), opens addresses and folders, and runs commands (`regedit`, `lock`, `restart`) |
| Windows key + 1 to 9 | Open or switch to that app on the bar; add Shift for a new window |
| Windows key + S | Search |
| Settings, in the menu | Icon sizes, bar height, position, colors, what the bar shows, and everything that can be switched on or off |
| Hide when not in use (Settings) | The bar slides away; touch the edge of the screen or press the Windows key to bring it back |
| Settings > Add apps | Choose apps, files or folders for the taskbar |
| Drag a tile from the menu onto the bar | Add it to the taskbar |
| Drag an app on the bar | Move it |
| Drag a tile in the menu | Move it, or drop it on a category |
| Point at an open app | Window previews: click to switch, middle-click or the cross to close |
| Type `timer 10m tea` in the menu | Start a timer; click it on the bar to pause, add a minute or cancel |
| Clipboard, in the menu | The last 25 texts you copied: click one to paste it, right-click for more |
| Right-click an app or file in the menu | Add it to the taskbar, or choose which categories it is in |
| Right-click a category | Rename or delete it |
| Music | Click the cover to open the player, or use previous / play / next |
| Click an app | Open, switch to, or minimise it (a list appears if it has several windows) |
| Middle-click or Shift-click an app | New window; Ctrl+Shift-click runs it as administrator |
| Scroll over an app | Go through its windows |
| Scroll over an empty part of the bar | Volume |
| Hold a file over an app | Brings the app forward; drop it on the bar to open it with that app, or on an empty part to keep it there |
| Thin line at the right end | Show the desktop |
| Right-click an app | Recent files, private window (browsers), run as administrator, show in folder, keep on or remove from the taskbar, close, force quit |
| Volume | Scroll to change, click for the volume of each app and the output device, middle-click to mute |
| Click the song | Now playing: large cover, seek, shuffle and repeat; click the cover to open the player |
| Volume keys | LightBar's own slider (switch it off in Settings) |
| Click your picture or the banner in the menu | Change picture, banner, name, and what the page shows |
| Type `note buy milk` in the menu | Add a note; click a note to tick it off |
| Clock | Calendar, with a button for notifications |
| Network or battery | Quick settings: Wi-Fi, Bluetooth, night light, dark mode, microphone, keep awake, screenshot, volume, brightness |
| Click the weather | Forecast by hour and day |
| Click CPU / RAM | Task Manager |
| Click the small arrow | Slide the tray icons out, or away again |
| Right-click empty space | Glass style, colors, show or hide things, add apps, hide when not in use, move, Settings, Exit |

## Building it yourself

You need [Rust](https://rustup.rs) 1.83 or newer. Double-click `dev.cmd` once to build and install it. After that, whenever the code in this folder changes, LightBar builds the new version in the background and switches to it. It waits while a full-screen game is running. If a build fails, the bar you have keeps running and the error is in `build.log`.

To publish a new version, raise `version` in `Cargo.toml`, then make a [new release](https://github.com/Khndgai/lightbar/releases/new) with a new tag such as `v1.5.0`. GitHub builds the setup file and adds it a few minutes later.

## Good to know

The red number on an app is its unread messages, for apps that put it in their window title, such as Discord or WhatsApp.

File search looks at names in your Desktop, Documents, Downloads, Pictures, Music and Videos folders. The list stays in memory on your PC and is dropped after ten minutes without searching. Only choosing "Search the web" sends what you typed to Google.

Settings are saved in `%APPDATA%\LightBar`. Delete that folder to reset.

To make the glass clearer or darker, change `TINT_BLURRED` / `TINT_CLEAR` in `src/theme.rs`.

Blurred glass needs Settings > Personalization > Colors > Transparency effects. Without it you get clear glass.

Weather data: [Open-Meteo](https://open-meteo.com) (CC BY 4.0). The city name and its coordinates are sent there every half hour.

Update checks only ask GitHub for the newest version number; nothing about you or your PC is sent along.

Clipboard history is kept in memory only and is gone when LightBar closes. Texts that password managers mark as private are skipped.

Your categories are in `categories.txt` in the settings folder. Delete it to sort your apps again.

**Match wallpaper** takes its colors from the preview picture of your Wallpaper Engine wallpaper, or from the normal Windows wallpaper when Wallpaper Engine isn't running.

Animation speed is set at the top of `src/anim.rs` (`QUICK`, `NORMAL`, `SLOW`).

Replacing the Windows taskbar only hides it. A tiny second `lightbar.exe` waits in the background and brings it back if LightBar closes. After a crash it also starts LightBar again. If it ever goes missing: Ctrl+Shift+Esc, right-click Windows Explorer, Restart.

Code: `find.rs` (search), `dropping.rs` (files dragged over the bar), `start_settings.rs` (the settings page), `start_page.rs` and `home.rs` (the menu's home page), `vinyl.rs`, `quick.rs` (Wi-Fi, Bluetooth, night light, brightness), `osd.rs` (volume and brightness slider), `menu.rs` (right-click menus), `panel.rs` (previews, volume, calendar, forecast), `clipboard.rs`, `timers.rs`, `dates.rs`, `winkey.rs` (Windows key), `tray.rs` (tray icons), `taskbar.rs` (replacing the Windows taskbar), `network.rs`, `install.rs` (shortcuts, updates), `anim.rs` (motion), `wallpaper.rs` (wallpaper colors), `media.rs` (music), `categories.rs` (sorting apps), `weather.rs`, `stats.rs` (CPU and memory), `start.rs` (start menu), `theme.rs` (colours, glass), `main.rs` (bar, input, docking), `apps.rs` (windows, icons, pins), `audio.rs` (volume), `canvas.rs` (drawing).

If an animation stutters: put an empty file called `frames.on` next to this one and restart the bar. It then writes frame timings (nothing else) to `frames.log`. Delete `frames.on` to stop.
