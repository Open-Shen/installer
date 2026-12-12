# Open Shen installer

One-click installer, repairer and uninstaller for Open Shen, built with GPUI Kit. One file per
platform: `open-shen-installer.exe` (Windows x64) and `open-shen-installer` (Linux x64/arm64).

Opening it shows a small window that installs with the defaults after a 3 second countdown.
`Customize installation…` stops the countdown and opens a second window with presets and every
option. Running it again once Open Shen is installed offers `Update / Repair` and `Uninstall…`.

## CLI

```
open-shen-installer [--config=<path>]              open the window
open-shen-installer help
open-shen-installer install   [--config=<path>]    install without a window
open-shen-installer uninstall [--config=<path>]    uninstall without a window
```

`install` and `uninstall` print progress and exit non-zero on failure. On Windows the exe is a
GUI program, so cmd.exe doesn't wait for it: run `start /wait open-shen-installer.exe install`
to get the exit code in `%ERRORLEVEL%`. Windows' installed-apps entry runs
`open-shen-installer.exe uninstall --gui`, which opens the window at the uninstall confirmation.

`uninstall --config` uninstalls the copy in that file's `install_dir`. If that folder isn't the
default and holds no install, it stops with an error instead of uninstalling a different one.

## Config file

Every key is optional; missing keys take the default shown (for paths, in the comment). Options that conflict are forced off
the same way the window disables them (see `Config::locked` in `src/config.rs`), and a preset
other than `custom` decides `patch_game`, `install_server` and `install_launcher` itself. Unknown
keys are ignored with a warning. Paths are used as written: `%VAR%`, `$VAR` and `~` are not
expanded, and relative paths are relative to the current folder.

```toml
preset = "custom"             # server-only | client-only | launcher-only | custom
game_dir = "C:/Program Files/HoYoPlay/games/Genshin Impact game"   # default: auto-detect
# Defaults: C:/Users/<you>/AppData/Local/Genshin Impact/open-shen on Windows,
# /home/<you>/.local/share/Genshin Impact/open-shen on Linux (under XDG_DATA_HOME when set).
install_dir = "D:/Games/open-shen"
# Defaults: C:/Users/<you>/AppData/Roaming/Genshin Impact/open-shen on Windows,
# /home/<you>/.config/Genshin Impact/open-shen on Linux (under XDG_CONFIG_HOME when set).
user_dir = "D:/Games/open-shen-data"
patch_game = true
edition = "offline"           # offline | patch
gm_panel = true               # the in-game GM panel; needs patch_game
install_server = true
resources_url = "https://…"   # default: Open Shen Resources from autopatch
install_launcher = true       # false on linux-arm64, which has no YS Compass build
copy_installer = true
add_to_programs = true        # Windows only
shortcut = true               # Start Menu on Windows, applications menu on Linux
registry = true
purge_user_data = false       # uninstall: also delete user_dir
wine_prefix = "/path/to/pfx"  # Linux: prefix that gets the registry keys; default: auto-detect
autopatch_url = "https://autopatch.openshen.net"

[versions]                    # "latest" or a version from the manifest
bin = "latest"
client = "latest"
compass = "latest"
resources = "latest"
gm = "latest"
```

Rules: `offline` needs the server, game patching and registry keys, and is never used by the
`client-only` preset. On Linux it also needs the game's Wine prefix (a folder with `user.reg`),
found from the launcher or `wine_prefix`; without one install stops before touching anything. No
registry keys means no uninstaller copy and no installed-apps entry; no uninstaller copy means no
installed-apps entry. No YS Compass means no shortcut.

`install_dir` must be empty, missing, or an earlier Open Shen install folder; `user_dir` must be
empty, missing, the default folder, or one an earlier install made (it holds `.open-shen-data`). Neither may be inside the other or the game folder, or
contain them.

## After installing

A window install that patches the game with the offline edition starts the game when it finishes:
through the shell on Windows, so the game's admin prompt appears, and with `wine` in the game's
prefix on Linux. The CLI never starts it, and the sandbox only logs what it would start.

## What it writes

| | Windows | Linux |
| --- | --- | --- |
| Server, YS Compass, uninstaller | `install_dir/open-shen.exe`, `ys-compass.exe`, `open-shen-installer.exe` | same names without `.exe` |
| Resources | `user_dir/resources.zip`, plus an empty `.open-shen-data` marker | same |
| Server keys | `user_dir/server/resources/keys/`: `server.der` and `password.der`, fresh RSA-2048 keys made on the first install, and the bundled `client/2.der` to `5.der`; a key already there is never replaced, but a `.der` left empty or cut off is written again; a client key counts by the number in its name, so `03.der` is key 3, and a file in `client/` the server would refuse gets a warning, not deleted | same, readable by their owner only |
| Client | `<game>/<GenshinImpact_Data or YuanShen_Data>/Plugins/Astrolabe.dll`; the original is copied to `<game>/AstrolabeOrig.dll`, where the client loads it, and to `install_dir/AstrolabeOrig.dll` | same, inside the Wine prefix |
| GM panel | `<game>/mods/open-shen-gm.dll`, listed in `chainload` in `<game>/config.toml`; other keys and comments there are kept | same |
| Install locations | `HKCU\Software\Open Shen`: `InstallDir`, `UserDir`, `GameDir`, `Version` | `$XDG_CONFIG_HOME/open-shen/install.toml`, and the same keys in the game prefix's `user.reg` as `Z:\` paths |
| Trusted server, offline edition only | `HKLM\Software\Open Shen` (64-bit view): `ServerPath`, `ServerSha256`, `UserDir` | the same values in the game prefix's `system.reg`, paths as `Z:\` paths |
| Installed apps | `HKCU\…\Uninstall\Open Shen` | not offered |
| Shortcut | Start Menu `YS Compass.lnk` | `$XDG_DATA_HOME/applications/ys-compass.desktop` |
| Repair and uninstall state | `install_dir/installer-state.toml`, written after patching and at the end | same |
| Replaced exes on update | `install_dir/open-shen.old`, `ys-compass.old` (Windows can't overwrite a running exe), deleted right away unless still running | not needed |

Uninstall deletes only the files above from `install_dir`, then the folder if nothing else is
left in it. On Windows a file that is still running is left in place and named in the log. "Also
delete server data" (`purge_user_data`) deletes `user_dir` with everything in it, but only when it
holds `.open-shen-data` or is the default folder. Without it the server keys stay with the rest of
`user_dir`. A repair that stops patching
the game, or points at a different game folder, first restores the game it patched before.
Restoring the game, and a repair with `gm_panel = false`, also take out the GM panel and its
`chainload` entry. The panel has its own path, so YS Compass's GM toggle (`mods/gm_overlay.dll`)
never touches it, and Compass skips its own panel while this one is in the game.

The offline client starts the server itself, unelevated, as the desktop user. Before starting it,
the client checks the server exe against the HKLM values. This is an integrity check, not a
security boundary: only an administrator can change the values, but the files they point to stay
writable by the user. Every install or repair with the offline edition writes the values before it
patches the game, with `ServerSha256` the lowercase SHA-256 of the installed `open-shen.exe`. A
repair that leaves the offline edition, and uninstall, delete them before they restore the game,
then the key once it is empty. They are only deleted while `ServerPath` points into that install's
`install_dir`, so a second install's values stay. An install that replaces the server but writes
no values, such as the patch edition or the `server-only` preset, first deletes the values its
previous install wrote, as above. Values that still point at its `open-shen.exe` after that,
written by an install it has no state for, get only `ServerSha256` rewritten; if that UAC prompt
is refused, the install warns and carries on.

The game folder needs administrator rights when it sits under Program Files, and the HKLM values do
when they change; only the patch, restore and server hash steps ask for UAC, through a re-launch
of the installer. The elevated step changes only the game folder and HKLM; when it fails, it leaves its
error in a new temp file that the installer reads and reports.

On Linux the installer edits `user.reg` and `system.reg` directly. A `wineserver` still running in
that prefix keeps the registry in memory and writes it back when it exits, which drops the edit:
close the game and its launcher before installing.

A game run by a Flatpak launcher (Twintail, An Anime Game Launcher, Steam) cannot see the default
`install_dir` and `user_dir`, so the offline edition cannot start the server. For every Flatpak
launcher that holds the game folder, the install runs `flatpak override --user
--filesystem=<install_dir> --filesystem=<user_dir> <app id>`. The override persists until you
uninstall, which takes it back with `--nofilesystem`, and the launcher needs a restart for either
change. Flatpak Steam's id is `com.valvesoftware.Steam` (untested). If `flatpak` is missing or
refuses, the install warns and, where a command would help, prints it to run by hand. A folder
name with a `:` in it, or one under `/usr`, `/etc` or `/app`, cannot be granted at all: choose
another folder.

Game detection checks, in order. Windows: HoYoPlay registry keys (global, CN, Bilibili), the
legacy launcher's uninstall key and `config.ini`, Epic manifests, the game's own Unity log, then
common folders on drives C: to Z:. Linux: Twintail Launcher's `storage.db`, An Anime Game
Launcher's `config.json` (both native and Flatpak), and Steam non-Steam shortcuts with their
Proton prefix.

Download paths and the manifest schema: [docs/autopatch-api.md](docs/autopatch-api.md).

## Build

```
cargo build --release                                              # Linux
cargo build --release                                              # Windows, on Windows (needs fxc.exe)
cargo xwin build --profile cross-release --target x86_64-pc-windows-msvc   # Windows, from Linux
```

Pushing a `v*` tag runs `.github/workflows/release.yml`, which publishes
`openshen-installer-windows-x64.exe` and `openshen-installer-linux-x64.AppImage` to a GitHub
release. openshen.net finds the installer by those names. A tag with a `-` (`v1.0.0-rc.1`) is
published as a pre-release.

## Sandbox

`scripts/sandbox.py` runs the debug build against `target/sandbox/`: a throwaway home, a fake
game (`pfx/drive_c/Games/Genshin Impact`) and a mock autopatch server on localhost. Nothing outside
`target/sandbox/` is touched. Linux only.

```sh
cargo build
python3 scripts/sandbox.py            # fresh run: game not found, pick the fake GenshinImpact.exe
python3 scripts/sandbox.py --found    # game path pre-filled, the true one-click path
python3 scripts/sandbox.py            # again after an install: Update / Repair and Uninstall
python3 scripts/sandbox.py --uninstall
python3 scripts/sandbox.py --fail     # dead server, the failure screen
python3 scripts/sandbox.py --reset    # start over; --rate 0.5 slows downloads (MB/s)
```

The redacted log lands in `target/sandbox/tmp/open-shen-installer.log`.
