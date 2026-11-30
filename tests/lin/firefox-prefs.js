// Firefox defaults for the LoOS Linux layer (copied to /usr/lib64/firefox/defaults/pref/ by boot/lin_app_test.sh).
// Vsync from a timer instead of Wayland frame callbacks: with frame-callback vsync Firefox shows its window but
// web content never paints (paint transactions wait forever). Open compositor bug, see docs/LINUX-COMPAT.md.
pref("widget.wayland.vsync.enabled", false);
