# Open Shen installer design

- System: Simple (Strata), `themes/theme.json` recoloured to the openshen.net iris palette. `.SystemUIFont`.
- Follows the OS light/dark setting in every window (`Theme::sync_system_appearance`).
- Layout: main window is a 420 x 230 utility card (min size, resizable so Wayland doesn't pin
  max to min). Opening the log asks for 190 px more; actions sit above the log and the log
  fills whatever height the compositor grants (Hyprland refuses client resizes, so it scrolls).
  Customize is `stacked-utility`: 500 px wide, one scrolling column of sections, a footer strip
  with a hairline holding Back/Cancel and the primary action.
- Signature: the countdown fill behind `Customize installation…` and `Done`, draining right to
  left in `progress.bar` at 22 % alpha. Reduced motion steps it once per second.
- Lexicon: Install, Update / Repair, Uninstall…, Customize installation…, Done, Retry, Close.
  "Install locations" is the user-facing name for the registry keys.
- States: countdown, customizing, ready, game not found, running, done, failed (log opens
  automatically), installed, confirm uninstall. Locked options stay visible, disabled, with the
  reason as their help line.
- Kept WARN: `many-primaries` in `InstallerView::body`; each match arm is a separate screen with
  one primary.
- Squint test: run on Linux (Hyprland, dark). Light theme not seen. Windows exe CLI verified under
  Wine; its GUI not seen (bare Wine prefix has no fonts DirectWrite can resolve).
