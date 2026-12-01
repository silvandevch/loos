<!-- Generated from crates/loos-shell/src/config.rs (config::markdown). Do not edit: change the schema and run
     LOOS_BLESS=1 cargo +1.97.1 test -p loos-shell docs_match_schema   (from crates/) -->
# LoOS shell configuration

Every setting the shell reads is one line `key=value`. This page lists all of them; nothing else is read.

## Where settings live

| Source | Wins over | Written by |
|---|---|---|
| Defaults (the table below) | | the shell source (`crates/loos-shell/src/config.rs`) |
| Machine config (first 2 KiB of the installed config area) | defaults | the installer |
| `[shell]` slot (last 2 KiB of the config area) | machine config | the shell, whenever a setting changes (GUI, Quick Settings, shortcuts) |
| Kernel command line (`loos.look=<id>`, `loos.night=<0-100>`, `scale=<pct>`) | everything, for this boot only | you, at boot |

The Settings app is a view over these keys: changing a toggle writes the key, and the shell saves the `[shell]` slot
about a second later. The slot holds only values that differ from the defaults. Account data (password hashes) is never
in the slot, so a settings write cannot damage it. Live systems (not installed) keep settings for the session only.

## Format

```
# Lines starting with '#' are comments.
[shell]
ui.base=nord
ui.accent_hex=#88C0D0
wm.tiling=1
```

- One `key=value` per line; everything after the first `=` is the value. No quoting, no spaces around `=`.
- Lines before any `[section]` and inside `[shell]` are settings. Other sections (`[accounts]`) are not settings.
- A line with an unknown key or an invalid value is skipped and reported on the serial log
  (`config: line 4: ui.radius=99: expected a whole number -1..24`); the other lines still apply.
- Applying a **Look** (Settings > Looks, or `loos.look=<id>`) writes the Look's keys; each stays editable afterwards.

## Keys

