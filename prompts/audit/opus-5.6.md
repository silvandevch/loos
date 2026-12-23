You are Claude Opus 5.6, working on LoOS, a from-scratch x86-64 OS. Repository: /run/media/silvan/DATA/LoOS.
Work in /run/media/silvan/DATA/LoOS itself, on branch master (check with `git branch --show-current`).
Read first: docs/AUDIT-2026-12-22.md (findings F1, F2, sections 2.4 and 8), docs/SOURCE-POLICY.md, src/kernel/boot/persist.c.

YOUR JOB: one file system, and user files that survive a reboot.

Today the desktop keeps files in RAM (crates/loos-shell/src/backend_mem.rs) and invents demo files and disks
(seed_backend in desktop.rs). Compat programs use a second RAM tree (MemFs, crates/loos-lin/src/fs.rs). The installer
formats a btrfs partition that the kernel never mounts. persist.c (commit 70cfc81) snapshots compat-side changes; it was
not part of the audit, so read it and check what it really covers before designing.

Steps:
1. Trace every file read and write path. Write the design (one page, docs/VFS.md): one kernel VFS, RAM fs as first
   backend, btrfs as the persistent one, what happens to persist.c. Stop and get the user's approval of it.
2. Point the desktop and the Linux layer at the one tree. Remove the demo data outside tests.
3. Mount the installed btrfs partition read/write using the existing crates/loos-btrfs*, with flush/barriers.
4. Fix the failing loos-btrfs-ops swapfile test.

Done means: create, edit and delete a file from Files and from a Linux program, reboot, state is correct; repeated
power-cuts in QEMU leave a file system that passes `btrfs check`; add a boot test for both.

You own: crates/loos-vfs, loos-btrfs, loos-btrfs-ops, kffi/src/compat.rs, the file parts of kffi/src/lin.rs,
loos-lin/src/fs.rs, loos-shell/src/backend*.rs and desktop.rs, persist.c. Three other AIs work at the same time: do not
edit their files. kmain.c and shellhost.c belong to Sonnet; keep any change there to a few lines in its own commit.

Rules: all four AIs work in this same checkout on the same branch, master. Do not create or switch branches or worktrees. Commit small, clear messages, and only your own files, by path: `git add <new files>`, then `git commit -m "..." -- <your paths>`, because the staging area is shared too (never `git add -A` or `commit -a`). Never stash, reset, restore, clean or rebase: others have uncommitted work here. Never push or merge. If a build or test breaks in a file you do not own, report it instead of fixing it. Put build
trees under build/, not /tmp. QEMU windows stay visible (never set QEMU_DISPLAY=none). Never copy code from the NT source
tree. Never say something works unless you ran it; report what you ran, what failed and what you did not test.
