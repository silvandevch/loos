// LoFox defaults — installed as firefox/defaults/pref/lofox.js in the LoOS
// Linux (Lin) root. Defaults only: the user can change every one of these in
// about:config. Hard privacy locks live in distribution/policies.json.
//
// Vsync: stock Wayland frame callbacks. LoOS presents frames at the display
// rate and answers wl_surface.frame callbacks with the presentation time, so
// no timer fallback is needed. (If a future regression stalls content paint,
// setting widget.wayland.vsync.enabled=false here is the documented fallback;
// see docs/LOFOX.md.)
pref("widget.wayland.vsync.enabled", true);

// --- privacy: nothing phones home -------------------------------------------
pref("toolkit.telemetry.enabled", false);
pref("toolkit.telemetry.server", "");
pref("datareporting.policy.dataSubmissionEnabled", false);
pref("app.shield.optoutstudies.enabled", false);
pref("extensions.getAddons.showPane", false);
pref("extensions.htmlaboutaddons.recommendations.enabled", false);
pref("browser.discovery.enabled", false);
pref("browser.newtabpage.activity-stream.feeds.telemetry", false);
pref("browser.newtabpage.activity-stream.feeds.section.topstories", false);
pref("browser.newtabpage.activity-stream.showSponsored", false);
pref("browser.newtabpage.activity-stream.showSponsoredTopSites", false);
pref("browser.newtabpage.activity-stream.default.feeds.topsites", false);
pref("browser.ping.url", "");
pref("browser.send_pings", false);
pref("browser.send_pings.require same_host", true);
pref("beacon.enabled", false);

// --- privacy: network behaviour ----------------------------------------------
pref("network.dns.disablePrefetch", true);
pref("network.prefetch-next", false);
pref("network.http.speculative-parallel-limit", 0);
pref("network.predictor.enabled", false);
pref("network.trr.mode", 0); // DNS-over-HTTPS off: LoOS resolves via its own stack/settings
pref("network.cookie.cookieBehavior", 1); // block third-party cookies
pref("dom.security.https_only_mode", true);
pref("dom.security.https_only_mode_ever_visited", true);

// --- privacy: Safe Browsing is opt-in only (lookups leave the machine) -------
pref("browser.safebrowsing.malware.enabled", false);
pref("browser.safebrowsing.phishing.enabled", false);
pref("browser.safebrowsing.downloads.enabled", false);
pref("browser.safebrowsing.blockedURIs.enabled", false);

// --- privacy: no autofill, no geolocation, no notifications by default -------
pref("extensions.formautofill.available", "off");
pref("signon.autofillForms", false);
pref("geo.enabled", false);
pref("geo.provider.network.url", "");
pref("permissions.default.geo", 2);
pref("permissions.default.camera", 2);
pref("permissions.default.microphone", 2);
pref("permissions.default.xr", 2);
pref("dom.webnotifications.enabled", false);
pref("permissions.default.desktop-notification", 2);

// --- search: local control, no suggestions ------------------------------------
pref("browser.search.suggest.enabled", false);
pref("browser.urlbar.suggest.searches", false);
pref("browser.urlbar.suggest.quicksuggest", false);
pref("browser.urlbar.suggest.quicksuggest.sponsored", false);

// --- product: LoOS start page, restored session -------------------------------
pref("browser.startup.page", 1);
pref("browser.startup.homepage", "file:///usr/share/lofox/home.html");
pref("browser.displayed-form-history", true);
pref("places.history.enabled", true);
pref("browser.sessionstore.resume_after_crash", true);
pref("browser.sessionstore.max_resumed_crashes", 0);

// --- product: media and drawing -----------------------------------------------
// Firefox itself finds out whether there is a GPU, and draws with the processor
// where there is none.
pref("media.hardware-video-decoding.enabled", false);
pref("media.ffmpeg.enabled", true);

// --- product: smooth without a GPU -------------------------------------------
// Firefox starts spare content processes in advance, some seconds after a page
// loaded. Where every frame is drawn by the processor, that makes the first
// scrolling stutter; a new site opens a little later instead.
pref("dom.ipc.processPrelaunch.enabled", false);
