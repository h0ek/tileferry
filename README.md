# TileFerry

TileFerry is a GTK4 launcher for native Steam on Sway and Hyprland. It finds
installed games across Steam libraries and saves settings per Steam AppID.
Steam handles the game launch and Proton.

## Screenshots

![TileFerry game library](screenshots/game-library.webp)

![TileFerry game configuration](screenshots/game-configuration.webp)

## Requirements

- Linux with Sway or Hyprland IPC for adaptive profiles. Steam default works
  without compositor IPC. Flatpak Steam is outside the supported setup.
- GTK 4 and libadwaita. The installer and updater use Python 3.11+. The
  updater also uses GNU `timeout`.
- Gamescope profiles require Gamescope, GNU `timeout` and a working Vulkan
  driver. The overlay needs `mangoapp` from MangoHud. GameMode needs
  `gamemoderun`. Optional clipboard synchronization requires `wl-clipboard`
  (`wl-paste`) and `xclip`. Enable only the options your Gamescope build supports.
- Building from source needs Rust and Cargo 1.92+, a C linker, pkg-config,
  and the GTK 4 and libadwaita development packages. On Fedora these include
  `gtk4-devel` and `libadwaita-devel`.

## Install and update

Download the ZIP for your CPU from [GitHub Releases](https://github.com/h0ek/tileferry/releases).
Extract it and run this command from the extracted directory as your regular user.

```sh
python3 tileferry-install.py install
```

Open TileFerry from your application menu or run `~/.local/bin/tileferry`.
If the packaged binaries need newer system libraries, build and install on
your own system with `./install.sh` from the source checkout.

In **About TileFerry**, choose **Check for updates** and **Download and install**.
The application restarts after a successful update; if restarting fails, close
and reopen it manually. Installer-managed builds check GitHub for a newer release
with a verified ZIP for the current architecture. Stable builds follow the
stable channel. If the About window has no updater, install the new ZIP
manually. Updates retain your profiles and the Steam helper path.

To uninstall, run `python3 tileferry-install.py uninstall` from the extracted
directory, or `./uninstall.sh` from the source checkout. This keeps your
profiles and leaves a passthrough at the helper path so Steam Launch Options
still work. Remove those entries before uninstalling with `--remove-helper`.

## Launch a game

1. Open a game's **Configure** dialog, choose a profile and save it.
   **Steam default** uses the game's current Steam Launch Options.
   **Gamescope** sets the game and output sizes independently and offers
   scaling filters such as FSR, cursor grab and nested refresh settings.
   **Gamescope + legacy Unity** also passes Unity's screen arguments.
   **Custom command** accepts an argument template with one standalone
   `{command}` and optional `{width}` and `{height}` placeholders.
2. For an adaptive profile, paste the helper line from the dialog into
   **Steam → Properties → Launch Options** for that game.
3. Press **Play** in TileFerry. The helper uses the focused output and workspace
   captured for the launch. It places the wrapper window on that workspace when
   it can still find the workspace and identify the window by its PID.

The Play button shows **Launching…** while waiting for Steam and the helper,
then **Running** once the helper starts the game command. It becomes available
again when the tracked command exits, or shows **Retry** after a launch error.
Each game has its own status, including after searching, refreshing or hiding
the window to the tray. Use the helper in Steam Launch Options even for the
Steam default profile if you want full status tracking. Helper confirmation
can take up to two minutes. Without confirmation, the game may still be running
in Steam; TileFerry cannot track its lifetime. Check Steam before launching it again.

The game configuration is organized into **Display**, **Performance**,
**Window & input**, **Steam**, **Setups** and **Diagnostics** tabs.

In **Setups**, save a named snapshot of the current form, load it later,
replace it explicitly or delete it. Snapshots belong to a single Steam AppID.
The preview lists selected settings that differ from the built-in defaults.
Click **Save** to commit both the active configuration and setup changes;
**Cancel** discards them. Switching to Steam default retains Gamescope settings.

In **Display**, choose **Active monitor**, a fixed **Custom** size, or
**Adaptive** resolution (50–100% of the physical monitor size, optionally capped
by width). Adaptive sizing preserves the monitor's aspect ratio up to even-pixel
rounding. Set **Output resolution** to **Active monitor** for upscaling.
TileFerry does not change the physical monitor mode or force in-game graphics
settings. The game may still need its resolution selected in its own menu.

**Window & input** contains the outer window mode, cursor controls, backend
and validated additional Gamescope options. Available flags are checked
against the installed Gamescope build. **Performance** includes GameMode,
MangoHud, virtual display refresh and the Gamescope compositor GPU.

**Compositor fullscreen** starts Gamescope in borderless mode, then requests
fullscreen for its uniquely matched window through Sway IPC or Hyprland Lua IPC.
If IPC fails, the game keeps running; use your manual fullscreen binding.
This mode needs the Steam helper.

Use **Standalone Steam command** in the Steam tab to preview and copy a fixed Launch Options
line based on the current form and monitor. To use it, replace the helper line
and start from Steam. The fixed line has no automatic workspace placement,
compositor fullscreen, clipboard synchronization or TileFerry launch diagnostics.

In **Diagnostics**, **Launch without Gamescope** lets you test a game
with Steam's original arguments while keeping its Gamescope settings. You can
view the last command, per-game log and environment report, including monitor
scales and physical sizes. Optional wrapper output capture retains a rolling
fragment of up to 128 KiB per stream for each game in the private TileFerry
state directory. Review commands and logs before sharing.

### Clipboard synchronization

In **Window & input**, enable **Clipboard synchronization** for a Gamescope
profile to forward host Wayland clipboard text to that game's Xwayland display.
The option is disabled by default, is saved in named setups, needs the
TileFerry helper and Gamescope readiness notification support, and is ignored
when bypassing Gamescope. Install `wl-clipboard` and `xclip` (on Fedora:
`sudo dnf install wl-clipboard xclip`). If synchronization is unavailable,
the game can still launch normally. Check the launch log for status.

The bridge runs while Gamescope is alive, uses its reported Xwayland display,
and never writes clipboard contents to files or logs. It forwards UTF-8 text
up to 1 MiB, skips data marked sensitive, and avoids rewriting an identical
nested selection. It does not forward images or the primary selection.
**Enable only for trusted games:** copied passwords, tokens and other private
text may still be exposed, since applications do not always mark sensitive
clipboard data. TileFerry does not intentionally write to the host clipboard;
Gamescope's own clipboard behavior depends on its backend and version.

## Application settings

Open **Settings** from the main window or the system tray. TileFerry supports
StatusNotifierItem trays such as Waybar's `tray` module. You can hide the window
when a game starts, restore it when the last tracked game exits (or keep it in
the tray), close the window to the tray, or start TileFerry in the tray. If the
tray host is unavailable, the window stays visible; if the host disappears
while hidden, the window is restored. The tray menu can show the window, open
Settings, display the tracked game status, or quit TileFerry. Opening TileFerry
again activates the existing instance on the session bus.

Automatic game hiding and restoration require `tileferry-run` in Steam Launch
Options, including when using the Steam default profile. TileFerry tracks game
commands started through its Play button and the helper, not Steam's client
process or games started elsewhere. If the helper does not confirm the launch,
TileFerry stays visible. A game or wrapper that detaches from its launch command
may not have an accurately tracked lifetime. The application does not stop
running games when it quits.

**Launch Steam silently** passes `-silent` to native Steam. Steam still runs
and handles Proton, downloads and authentication; existing Steam windows and
required dialogs may remain visible.

## Package a release

Run `./package-release.sh` on Linux. It builds both binaries with the lockfile
and writes `target/dist/tileferry-linux-<architecture>.zip`. Attach the ZIP
with that name to the GitHub Release tagged `v<version>` from `Cargo.toml`.
GitHub's autogenerated source archives are for source builds.

TileFerry is licensed under MIT.
