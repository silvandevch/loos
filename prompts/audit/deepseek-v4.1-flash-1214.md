You are DeepSeek V4.1 Flash 1214, working on LoOS, a from-scratch x86-64 OS. Repository: /run/media/silvan/DATA/LoOS.
Work in /run/media/silvan/DATA/LoOS itself, on branch master (check with `git branch --show-current`).
Read first: docs/AUDIT-2026-12-22.md (section 0.1, finding F6, roadmap P0), docs/SOURCE-POLICY.md. Use high reasoning
effort.

YOUR JOB, in order:

1. Green tests. Run `cargo +1.97.1 test --workspace --offline --no-fail-fast` in crates/ and CTest. Known failures: the
   loos-prism Foundation test (check whether the expected output or the code is wrong), loos-shell
   keyboard_navigation_wraps and wallpaper_and_title_bar_menus, CTest rust.workspace and boot.loader_core. Fix causes.
   Never delete, skip or loosen a test just to make it pass; if an expected value was wrong, say why. The btrfs-ops
   swapfile failure belongs to Opus.
2. Driver signing. Today a signature is only checked against the certificate inside the file (verify_signature_only in
   loos-security/src/codesign.rs), unsigned .sys/.ko load, and kffi/src/drivers.rs sets allow_unverified: true. Verify
   against a pinned LoOS root and refuse unsigned by default, for boot modules, downloads and the catalog. Test builds
   use a test root. No private key goes in the repository; ask the user where the release key lives.
   Done: tests show unsigned, self-signed and tampered images refused and a correctly signed one loaded; the sys_test.sh
   and ko_test.sh boot tests still pass.
3. CI. In .github/workflows, add a kernel build and QEMU boot tests on every push (no KVM on hosted runners, so set
   timeouts for emulation). Make sure a failing Rust test fails the job.

You own: loos-security/src/codesign.rs, loos-kmod, loos-syshost, loos-drivers (manager, catalog), kffi/src/drivers.rs,
kdrivers.rs, tools/ signing scripts, .github/, tests. Three other AIs work at the same time: do not edit their files.

Rules: all four AIs work in this same checkout on the same branch, master. Do not create or switch branches or worktrees. Commit small, clear messages, and only your own files, by path: `git add <new files>`, then `git commit -m "..." -- <your paths>`, because the staging area is shared too (never `git add -A` or `commit -a`). Never stash, reset, restore, clean or rebase: others have uncommitted work here. Never push or merge. If a build or test breaks in a file you do not own, report it instead of fixing it. Put
build trees under build/, not /tmp. QEMU windows stay visible on this machine (never set QEMU_DISPLAY=none). Never copy
code from the NT source tree. Never say something works unless you ran it; report what you ran, what failed and what you
did not test.
