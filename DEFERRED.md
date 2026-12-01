# DEFERRED — LoOS Shell

What is knowingly not done, one line each with the reason. Remove a line when it ships.

- `access.sticky_keys`, `access.uia`, `login.auto`: Settings stores them but nothing acts on them yet — accessibility (slice 8) and session work.
- Per-user settings: one machine-wide `[shell]` slot; accounts share it until multi-user session work (needs a per-account slot layout).
- `Desktop.launch` is an `Option<Vec<u8>>` in a struct that relies on all-zero being valid; zeroed it is `Some(empty)`, not `None` (harmless today, UB in principle) — fix with `Option<Box<_>>` like `cfg_saved`.
