//! The curated catalog. Entries are compiled in: opening the store never fetches a list.
//!
//! A catalog entry names the *source* platform, the *runtime* that executes it on LoOS, and the
//! package id the package service will resolve when the real `pkgd` is connected. Native entries
//! also carry the Start target, so the store can launch them directly.

/// Where an application comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A Windows application (Win32 or Wine).
    Windows,
    /// A Linux application (ELF / `.deb`).
    Linux,
    /// A macOS application (Mach-O, run by Prism).
    MacOs,
    /// Written for LoOS.
    Loos,
}

impl Source {
    /// In display order.
    pub const ALL: [Source; 4] = [Source::Loos, Source::Windows, Source::Linux, Source::MacOs];

    /// Human label ("Windows", "Linux", "macOS", "LoOS").
    pub const fn label(self) -> &'static str {
        match self {
            Source::Windows => "Windows",
            Source::Linux => "Linux",
            Source::MacOs => "macOS",
            Source::Loos => "LoOS",
        }
    }

    /// Stable id for persistence and tests.
    pub const fn id(self) -> &'static str {
        match self {
            Source::Windows => "windows",
            Source::Linux => "linux",
            Source::MacOs => "macos",
            Source::Loos => "loos",
        }
    }

    /// Signature color used for the source badge and sidebar dot.
    pub const fn color(self) -> u32 {
        match self {
            Source::Windows => 0xFF4C_9AFF,
            Source::Linux => 0xFFF5_B74A,
            Source::MacOs => 0xFFC9_B6FF,
            Source::Loos => 0xFF5F_E3C0,
        }
    }

    /// The layer that executes it.
    pub const fn runtime(self) -> &'static str {
        match self {
            Source::Windows => "Windows layer",
            Source::Linux => "Linux layer",
            Source::MacOs => "Prism",
            Source::Loos => "Native",
        }
    }

    /// Parses [`Source::id`].
    pub fn from_id(s: &str) -> Option<Source> {
        Source::ALL.iter().copied().find(|s2| s2.id() == s)
    }
}

/// What an application is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Category {
    /// Browsing, chat, mail, transfers.
    Internet,
    /// Writing, office, notes.
    Productivity,
    /// Editors, terminals, toolchains.
    Development,
    /// Video, audio, streaming.
    Media,
    /// Images, illustration, 3D.
    Graphics,
    /// Games and game tools.
    Games,
    /// Small tools and helpers.
    Utilities,
    /// Desktop, system, monitoring.
    System,
}

impl Category {
    /// In display order.
    pub const ALL: [Category; 8] = [
        Category::Internet,
        Category::Productivity,
        Category::Development,
        Category::Media,
        Category::Graphics,
        Category::Games,
        Category::Utilities,
        Category::System,
    ];

    /// Human label.
    pub const fn label(self) -> &'static str {
        match self {
            Category::Internet => "Internet",
            Category::Productivity => "Productivity",
            Category::Development => "Development",
            Category::Media => "Media",
            Category::Graphics => "Graphics",
            Category::Games => "Games",
            Category::Utilities => "Utilities",
            Category::System => "System",
        }
    }

    /// Stable id for tests and link targets.
    pub const fn id(self) -> &'static str {
        match self {
            Category::Internet => "internet",
            Category::Productivity => "productivity",
            Category::Development => "development",
            Category::Media => "media",
            Category::Graphics => "graphics",
            Category::Games => "games",
            Category::Utilities => "utilities",
            Category::System => "system",
        }
    }
}

/// How LoOS executes an application. The catalog tells the truth about the layer instead of
/// pretending every app is native.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runtime {
    /// Written for LoOS (Rust, `loos.h`).
    Native,
    /// Hand-written Win32 compatibility layer (`loos-winrt`).
    Win32,
    /// Windows programs through Wine on the Linux layer.
    Wine,
    /// Unmodified Debian/Ubuntu ELF binaries (`loos-lin`).
    LinuxElf,
    /// A Snap squashfs package (installed and launched from `/programs/snap`).
    Snap,
    /// A Flatpak deployment (runtime + app, launched through the bwrap shim).
    Flatpak,
    /// Mach-O binaries through Prism.
    Prism,
}

impl Runtime {
    /// Short label for the detail card.
    pub const fn label(self) -> &'static str {
        match self {
            Runtime::Native => "Native LoOS",
            Runtime::Win32 => "Win32 layer",
            Runtime::Wine => "Wine",
            Runtime::LinuxElf => "Linux ELF",
            Runtime::Snap => "Snap",
            Runtime::Flatpak => "Flatpak",
            Runtime::Prism => "Prism",
        }
    }

    /// One sentence explaining the execution path.
    pub const fn detail(self) -> &'static str {
        match self {
            Runtime::Native => "Built for LoOS and linked against the native SDK.",
            Runtime::Win32 => "Runs on the hand-written Win32 compatibility layer.",
            Runtime::Wine => "Runs through Wine on the native Linux layer.",
            Runtime::LinuxElf => "Runs unmodified as a Linux ELF binary.",
            Runtime::Snap => "Extracted from SquashFS and started from the Programs volume.",
            Runtime::Flatpak => "Runs from a Flatpak deployment through the non-sandboxed bwrap shim.",
            Runtime::Prism => "Runs Mach-O binaries through Prism.",
        }
    }

    /// Stable id for tests.
    pub const fn id(self) -> &'static str {
        match self {
            Runtime::Native => "native",
            Runtime::Win32 => "win32",
            Runtime::Wine => "wine",
            Runtime::LinuxElf => "linux-elf",
            Runtime::Snap => "snap",
            Runtime::Flatpak => "flatpak",
            Runtime::Prism => "prism",
        }
    }
}

/// One store entry.
#[derive(Clone, Copy, Debug)]
pub struct CatalogApp {
    /// Stable catalog id (`mozilla.firefox.windows`).
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// Publisher / project.
    pub publisher: &'static str,
    /// Origin platform.
    pub source: Source,
    /// Execution layer on LoOS.
    pub runtime: Runtime,
    /// Primary category.
    pub category: Category,
    /// Version shown in the detail card.
    pub version: &'static str,
    /// Download/install size.
    pub size_mb: u32,
    /// One line for the card.
    pub summary: &'static str,
    /// A short paragraph for the detail card.
    pub description: &'static str,
    /// Package id for the native service (winget/apt/Prism bundle).
    pub package: &'static str,
    /// License label.
    pub license: &'static str,
    /// Space-separated search tags.
    pub tags: &'static str,
    /// Installed with LoOS (native built-ins).
    pub preinstalled: bool,
    /// Start/launch target, for built-ins the shell can open.
    pub launch: Option<&'static str>,
    /// Highlight in Discover.
    pub featured: bool,
    /// Tile color.
    pub accent: u32,
}

const fn app(
    id: &'static str,
    name: &'static str,
    publisher: &'static str,
    source: Source,
    runtime: Runtime,
    category: Category,
    version: &'static str,
    size_mb: u32,
    summary: &'static str,
    description: &'static str,
    package: &'static str,
    license: &'static str,
    tags: &'static str,
    accent: u32,
) -> CatalogApp {
    CatalogApp {
        id,
        name,
        publisher,
        source,
        runtime,
        category,
        version,
        size_mb,
        summary,
        description,
        package,
        license,
        tags,
        preinstalled: false,
        launch: None,
        featured: false,
        accent,
    }
}

const fn native(
    id: &'static str,
    name: &'static str,
    publisher: &'static str,
    category: Category,
    version: &'static str,
    summary: &'static str,
    description: &'static str,
    package: &'static str,
    tags: &'static str,
    launch: &'static str,
    accent: u32,
    featured: bool,
) -> CatalogApp {
    CatalogApp {
        id,
        name,
        publisher,
        source: Source::Loos,
        runtime: Runtime::Native,
        category,
        version,
        size_mb: 0,
        summary,
        description,
        package,
        license: "MIT",
        tags,
        preinstalled: true,
        launch: Some(launch),
        featured,
        accent,
    }
}

const fn feat(mut a: CatalogApp) -> CatalogApp {
    a.featured = true;
    a
}

/// The compiled-in catalog, in curation order (native first, then Windows, Linux, macOS).
pub static CATALOG: &[CatalogApp] = &[
    // ---------------------------------------------------------------- native LoOS
    feat(native(
        "loos.browser",
        "LoOS Browser",
        "LoOS Project",
        Category::Internet,
        "1.0",
        "A local-first browser with tabs, history and bookmarks that never leave the desk.",
        "Tabs, back/forward history and bookmarks that survive a restart. Renders an HTML and CSS subset, local files and loos:// pages. It contains no socket code, so it cannot send a request, a ping or a crash report.",
        "loos-browser.exe",
        "web internet html tabs history bookmarks offline privacy",
        "loos-browser.exe",
        0xFF7C_8CFF,
        true,
    )),
    native(
        "loos.notepad",
        "LoNotepad",
        "LoOS Project",
        Category::Productivity,
        "1.0",
        "A compact editor for notes, config files and Windows paths.",
        "Opens and saves by path, handles LoOS paths and C:\\ paths, and supports typing, selection-free editing, page keys, mouse carets and wheel scrolling. Plugins can extend it without a network call.",
        "loos-notepad.exe",
        "text editor notes markdown config",
        "loos-notepad.exe",
        0xFFF2_C14E,
        false,
    ),
    native(
        "loos.cmd",
        "LoCmd",
        "LoOS Project",
        Category::Development,
        "1.0",
        "The LoOS command processor with Windows path habits.",
        "A small shell with help, cls, ver, whoami, cd, dir, type, mkdir, del and tasklist. It understands Windows-style paths and keeps an Up/Down history, so Windows muscle memory still works.",
        "loos-cmd.exe",
        "terminal shell console command prompt cmd",
        "loos-cmd.exe",
        0xFF62_E6C4,
        false,
    ),
    native(
        "loos.calculator",
        "LoOS Calculator",
        "LoOS Project",
        Category::Utilities,
        "1.0",
        "Fixed-point arithmetic with no floating point surprises.",
        "Buttons and keyboard, parentheses, percentages and unary minus, with twelve fixed decimal digits. The kernel path uses soft-float, so the calculator never depends on FPU state.",
        "calc.exe",
        "math arithmetic scientific calculator",
        "calc.exe",
        0xFFFF_8A65,
        false,
    ),
    native(
        "loos.taskmgr",
        "LoOS Task Manager",
        "LoOS Project",
        Category::System,
        "1.0",
        "See what runs, what it uses and what it may reach.",
        "Processes, CPU and memory in one honest window. It can end a process, and it shows the same network and permission state the Settings privacy pages read, so the two can never disagree.",
        "loos-taskmgr.exe",
        "processes monitor cpu memory task kill",
        "loos-taskmgr.exe",
        0xFFA7_8BFA,
        false,
    ),
    native(
        "loos.files",
        "Files",
        "LoOS Project",
        Category::Utilities,
        "1.0",
        "btrfs folders, volumes and file actions in one place.",
        "Browse the whole btrfs tree, mount volumes, open documents with the right app and copy files. Folders look like folders, not opaque blobs, and there is no cloud sidebar to hide.",
        "files",
        "files folders browse btrfs volumes copy",
        "files",
        0xFF5A_A9FF,
        false,
    ),
    native(
        "loos.settings",
        "Settings",
        "LoOS Project",
        Category::System,
        "1.0",
        "Privacy, network, accounts, Looks and display in one control center.",
        "The whole system control center: what may use the camera, which process opened a socket, how the desktop looks, and the local accounts that can sign in. Every default is private by design.",
        "settings",
        "preferences control panel privacy firewall accounts theme",
        "settings",
        0xFFF4_72B6,
        false,
    ),
    // ---------------------------------------------------------------- Windows
    feat(app(
        "mozilla.firefox.windows",
        "Firefox",
        "Mozilla",
        Source::Windows,
        Runtime::Wine,
        Category::Internet,
        "141.0",
        72,
        "The web, with an engine that cares about privacy.",
        "The full Firefox desktop browser for Windows, with its own rendering engine and extension support. On LoOS it runs through Wine on the Linux layer; tabs, history and profiles stay on this machine.",
        "Mozilla.Firefox",
        "MPL-2.0",
        "web browser mozilla firefox internet tabs extensions",
        0xFFFF_7A45,
    )),
    app(
        "microsoft.vscode.windows",
        "Visual Studio Code",
        "Microsoft",
        Source::Windows,
        Runtime::Wine,
        Category::Development,
        "1.104",
        108,
        "An editor, debugger and extension host in one window.",
        "A full code editor with the Windows build of VS Code, including language services, Git integration and the extension marketplace. Telemetry is off in the LoOS profile; extensions run locally.",
        "Microsoft.VisualStudioCode",
        "MIT (core)",
        "code editor ide debugger git extensions develop",
        0xFF4C_9AFF,
    ),
    app(
        "discord.discord.windows",
        "Discord",
        "Discord Inc.",
        Source::Windows,
        Runtime::Wine,
        Category::Internet,
        "1.0.9182",
        96,
        "Voice, video and text rooms for the communities you choose.",
        "The Windows desktop client for Discord servers, direct messages, calls and screen sharing. It runs in the Wine prefix, so the microphone and camera permission prompts still go through LoOS.",
        "Discord.Discord",
        "Proprietary",
        "chat voice video community calls discord",
        0xFF8B_93FF,
    ),
    app(
        "7zip.7zip.windows",
        "7-Zip",
        "Igor Pavlov",
        Source::Windows,
        Runtime::Wine,
        Category::Utilities,
        "24.09",
        2,
        "Archives in every common format, with no nag screen.",
        "A fast file archiver for 7z, ZIP, RAR, TAR, GZ and more. The Windows shell integration is optional; on LoOS the store wires it to Files so right-click extraction works.",
        "7zip.7zip",
        "LGPL-2.1",
        "archive zip 7z rar extract compress files",
        0xFFD6_A85F,
    ),
    app(
        "videolan.vlc.windows",
        "VLC media player",
        "VideoLAN",
        Source::Windows,
        Runtime::Wine,
        Category::Media,
        "3.0.21",
        48,
        "A media player that opens almost anything you hand it.",
        "Plays local video and audio without a codec pack, including network streams when you allow them. It is the same VLC interface, running through the Windows layer with no background update check.",
        "VideoLAN.VLC",
        "GPL-2.0",
        "video audio player media codec stream",
        0xFFFF_9F43,
    ),
    app(
        "valve.steam.windows",
        "Steam",
        "Valve",
        Source::Windows,
        Runtime::Wine,
        Category::Games,
        "1.0",
        410,
        "Your library, friends list and Proton games in one client.",
        "The Steam client for Windows, with the store, library, friends list and Proton compatibility tools. Games install into the LoOS data partition; the store does not preload or phone home until you sign in.",
        "Valve.Steam",
        "Proprietary",
        "games store library proton valve steam",
        0xFF7E_A6D9,
    ),
    app(
        "obsproject.obs.windows",
        "OBS Studio",
        "OBS Project",
        Source::Windows,
        Runtime::Wine,
        Category::Media,
        "31.0",
        132,
        "Record the screen and stream to the service you configure.",
        "Scene composition, capture sources, mixing and recording. Streaming endpoints are never filled in for you; you choose the server, and the privacy LED shows when OBS opens an outbound connection.",
        "OBSProject.OBSStudio",
        "GPL-2.0",
        "record stream video capture scenes obs",
        0xFFB8_B8C8,
    ),
    app(
        "libreoffice.libreoffice.windows",
        "LibreOffice",
        "The Document Foundation",
        Source::Windows,
        Runtime::Wine,
        Category::Productivity,
        "25.2",
        365,
        "Documents, spreadsheets and slides that stay in open formats.",
        "Writer, Calc, Impress, Draw and Base in the Windows build. It opens and saves ODF, Office formats and PDF without a subscription, and it does not upload documents anywhere.",
        "TheDocumentFoundation.LibreOffice",
        "MPL-2.0",
        "office writer calc impress documents spreadsheets slides",
        0xFFF5_C542,
    ),
    app(
        "qbittorrent.qbittorrent.windows",
        "qBittorrent",
        "qBittorrent Project",
        Source::Windows,
        Runtime::Wine,
        Category::Internet,
        "5.0",
        38,
        "A torrent client with a search-free, ad-free interface.",
        "An open-source BitTorrent client with a queue, RSS and a web UI. No bundled search toolbar and no ads; the LoOS firewall page shows every peer connection it opens.",
        "qBittorrent.qBittorrent",
        "GPL-2.0",
        "torrent bittorrent download p2p files",
        0xFF6F_B3FF,
    ),
    app(
        "gimp.gimp.windows",
        "GIMP",
        "GIMP Team",
        Source::Windows,
        Runtime::Wine,
        Category::Graphics,
        "3.0",
        310,
        "A full image editor for retouching, compositing and export.",
        "Layers, masks, curves, brushes and a long list of formats. This is the Windows build running through Wine, with the file dialogs and fonts provided by LoOS.",
        "GIMP.GIMP",
        "GPL-3.0",
        "image editor photo layers paint graphics",
        0xFF9B_8CFF,
    ),
    app(
        "notepad-plus-plus.notepadpp.windows",
        "Notepad++",
        "Don Ho",
        Source::Windows,
        Runtime::Wine,
        Category::Development,
        "8.8",
        12,
        "A fast tabbed editor for big logs and quick edits.",
        "Tabs, syntax highlighting, search across files and a light footprint. It runs in the Windows layer, and it opens LoOS paths through the same C:\\ mapping Files uses.",
        "Notepad++.Notepad++",
        "GPL-3.0",
        "text editor code logs tabs syntax",
        0xFF7A_D4A0,
    ),
    // ---------------------------------------------------------------- Linux
    feat(app(
        "mozilla.firefox-esr.linux",
        "Firefox ESR",
        "Mozilla",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Internet,
        "128.9",
        84,
        "The long-support Firefox, running as a native Linux binary.",
        "The Debian/Ubuntu Firefox ESR package, installed by the native apt engine and run directly on the Linux layer. No compatibility wrapper sits between the browser and the compositor.",
        "firefox-esr",
        "MPL-2.0",
        "web browser mozilla firefox esr internet linux",
        0xFFFF_8A5C,
    )),
    app(
        "mozilla.thunderbird.linux",
        "Thunderbird",
        "Mozilla",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Internet,
        "128.9",
        96,
        "Mail, calendar and feeds without a hosted account.",
        "A desktop mail client for IMAP, POP and local mailboxes, with a calendar and address book. Accounts live on this machine; the store never signs you into a hosted service.",
        "thunderbird",
        "MPL-2.0",
        "mail email calendar contacts thunderbird",
        0xFF7F_A8FF,
    ),
    app(
        "gnu.nano.linux",
        "GNU nano",
        "GNU Project",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Development,
        "7.2",
        1,
        "A small terminal editor that starts instantly.",
        "The friendly GNU editor for quick config edits, scripts and logs. It installs from Ubuntu main as a real .deb, verified against the repository SHA-256 before any file is written.",
        "nano",
        "GPL-3.0",
        "editor terminal text config quick nano",
        0xFF8B_D6A0,
    ),
    app(
        "curl.curl.linux",
        "curl",
        "Daniel Stenberg",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Development,
        "8.5",
        1,
        "Transfer URLs from scripts without a browser.",
        "The command-line transfer tool for HTTP, HTTPS, FTP and more, installed as the Ubuntu package. Useful for testing a local service or fetching a file you explicitly name.",
        "curl",
        "MIT",
        "http https download cli network transfer",
        0xFF6F_B3FF,
    ),
    app(
        "snap.hello-world",
        "Hello World (Snap)",
        "Snapcrafters",
        Source::Linux,
        Runtime::Snap,
        Category::Utilities,
        "6.4",
        0,
        "The canonical Snap example, installed from the Snap Store.",
        "Downloads the published .snap, verifies its SHA3-384, extracts the SquashFS and runs the default app command from the Programs volume. This is a non-sandboxed Snap path until mount namespaces and AppArmor land.",
        "snap:hello-world",
        "GPL-3.0",
        "snap hello world example squashfs store",
        0xFF6C_5CE7,
    ),
    app(
        "system.flatpak.linux",
        "Flatpak",
        "Flatpak Project",
        Source::Linux,
        Runtime::Flatpak,
        Category::System,
        "1.14",
        20,
        "The Flatpak client, libraries and the tooling for runtimes and apps.",
        "Installs Flatpak and its full dependency closure from Ubuntu (bubblewrap, libostree, xdg-dbus-proxy, gpgme, D-Bus). Inside LoOS the CLI opens a user installation, resolves a runtime and launches an app through the bwrap shim. Non-sandboxed until mount/user namespaces, seccomp and portals are enforced.",
        "flatpak",
        "LGPL-2.1",
        "flatpak sandbox flathub runtime apps",
        0xFF62_9EEF,
    ),
    app(
        "system.snapd.linux",
        "Snapd",
        "Canonical",
        Source::Linux,
        Runtime::LinuxElf,
        Category::System,
        "2.61",
        40,
        "The snap daemon and client, from Ubuntu universe.",
        "Installs snapd and the snap command. Starting a snap needs a squashfs mount, loop devices, mount namespaces and AppArmor confinement; those primitives are not in LoOS yet, so the Store does not claim a snap can run.",
        "snapd",
        "GPL-3.0",
        "snap snapd squashfs canonical runtime",
        0xFFE9_5420,
    ),
    app(
        "gnu.hello.linux",
        "GNU hello",
        "GNU Project",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Utilities,
        "2.10",
        0,
        "The classic first package: a tiny verified .deb install.",
        "GNU's hello program exists to demonstrate a working package. It is the smallest real install path in the Store: Ubuntu main metadata, a verified .deb, and a file written through the LoOS package sink.",
        "hello",
        "GPL-3.0",
        "hello example demo package test",
        0xFFF2_C14E,
    ),
    app(
        "gimp.gimp.linux",
        "GIMP",
        "GIMP Team",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Graphics,
        "3.0",
        285,
        "The native Linux build of the full image editor.",
        "The same layers, masks and brushes as the Windows entry, installed from the apt source and run as an ELF binary. Pick this one when you want the shortest path to the compositor.",
        "gimp",
        "GPL-3.0",
        "image editor photo layers paint graphics linux",
        0xFFB3_9DFF,
    ),
    app(
        "inkscape.inkscape.linux",
        "Inkscape",
        "Inkscape Project",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Graphics,
        "1.4",
        142,
        "Vector drawing with SVG as the working format.",
        "Paths, booleans, text on a path and a real SVG document model. The Linux build opens and saves standard SVG, so files move between tools without conversion.",
        "inkscape",
        "GPL-3.0",
        "vector svg illustration drawing design",
        0xFFC9_B6FF,
    ),
    app(
        "kde.krita.linux",
        "Krita",
        "KDE",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Graphics,
        "5.2",
        310,
        "A painting studio built for long sessions and big canvases.",
        "Brush engines, stabilisers, wrap-around mode and animation tools. The Linux package runs natively and uses the LoOS pressure-sensitive pointer path when a tablet is present.",
        "krita",
        "GPL-3.0",
        "paint drawing art brushes animation",
        0xFFFF_8FA3,
    ),
    feat(app(
        "blender.blender.linux",
        "Blender",
        "Blender Foundation",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Graphics,
        "4.4",
        420,
        "Modelling, sculpting, animation and rendering in one application.",
        "The complete Blender package for Linux: modelling, sculpting, shading, animation, video editing and Cycles rendering. On LoOS it runs natively and renders on the CPU until the GPU drivers land.",
        "blender",
        "GPL-3.0",
        "3d modelling animation render cycles sculpt",
        0xFFF2_A03D,
    )),
    app(
        "libreoffice.libreoffice.linux",
        "LibreOffice",
        "The Document Foundation",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Productivity,
        "25.2",
        340,
        "The native Linux office suite, with no online account.",
        "Writer, Calc, Impress and Draw from the Debian package set. Documents stay in ODF or Office formats on disk; nothing is uploaded and no cloud account is offered in the first-run flow.",
        "libreoffice",
        "MPL-2.0",
        "office writer calc impress documents spreadsheets linux",
        0xFFF2_D06B,
    ),
    app(
        "videolan.vlc.linux",
        "VLC media player",
        "VideoLAN",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Media,
        "3.0.21",
        52,
        "The native Linux player for local and network media.",
        "The same no-codec-pack player as the Windows entry, installed from apt and run as an ELF binary. It opens local files first and only touches the network for a URL you start.",
        "vlc",
        "GPL-2.0",
        "video audio player media codec stream linux",
        0xFFFF_B25E,
    ),
    app(
        "obsproject.obs.linux",
        "OBS Studio",
        "OBS Project",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Media,
        "31.0",
        128,
        "Screen capture, scenes and recording on the native layer.",
        "The Linux build of OBS, with PipeWire-style capture mapped onto the LoOS compositor. Streaming destinations are empty until you type one, and the firewall sees every attempt.",
        "obs-studio",
        "GPL-2.0",
        "record stream video capture scenes linux",
        0xFF9C_A3AF,
    ),
    app(
        "vscodium.vscodium.linux",
        "VSCodium",
        "VSCodium Project",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Development,
        "1.104",
        96,
        "VS Code without the Microsoft telemetry or branding.",
        "The community build of the VS Code editor, packaged for Linux with the default telemetry disabled. It keeps the extension workflow but points the marketplace at Open VSX.",
        "vscodium",
        "MIT",
        "code editor ide debugger extensions develop linux",
        0xFF6F_A8FF,
    ),
    app(
        "kde.kdenlive.linux",
        "Kdenlive",
        "KDE",
        Source::Linux,
        Runtime::LinuxElf,
        Category::Media,
        "25.02",
        380,
        "Non-linear video editing with a timeline that stays local.",
        "Multi-track editing, proxies, effects and rendering to common formats. The Linux build runs natively; media stays in the folders you choose and the project file is plain XML.",
        "kdenlive",
        "GPL-2.0",
        "video editor timeline render film",
        0xFF7F_D1C8,
    ),
    // ---------------------------------------------------------------- macOS (Prism)
    feat(app(
        "iina.iina.macos",
        "IINA",
        "IINA Project",
        Source::MacOs,
        Runtime::Prism,
        Category::Media,
        "1.4",
        68,
        "A macOS media player with native controls and a clean canvas.",
        "The macOS video player built on mpv, with picture-in-picture, a music mode and native trackpad gestures. On LoOS, Prism loads the Mach-O binary and maps its AppKit windows onto the compositor.",
        "com.colliderli.iina",
        "GPL-3.0",
        "video player macos media mpv",
        0xFF7D_E2D1,
    )),
    app(
        "rectangle.rectangle.macos",
        "Rectangle",
        "Ryan Hanson",
        Source::MacOs,
        Runtime::Prism,
        Category::Utilities,
        "0.85",
        9,
        "Snap and resize windows with keyboard shortcuts.",
        "A macOS window manager with halves, quarters, thirds and multi-monitor moves. The Prism port maps its Accessibility window calls onto the LoOS window manager, so the same shortcuts work.",
        "com.knollsoft.Rectangle",
        "MIT",
        "window snap tiling move resize macos",
        0xFFF5_B74A,
    ),
    app(
        "maccy.maccy.macos",
        "Maccy",
        "Alexey Bobrov",
        Source::MacOs,
        Runtime::Prism,
        Category::Utilities,
        "2.0",
        7,
        "A clipboard history you can search and paste from.",
        "Keeps a searchable local clipboard history and pastes the item you pick. History is stored on this machine only and can be cleared from the menu, with no sync or analytics.",
        "org.p0deje.Maccy",
        "MIT",
        "clipboard history paste copy macos",
        0xFFC9_B6FF,
    ),
    app(
        "keka.keka.macos",
        "Keka",
        "aone",
        Source::MacOs,
        Runtime::Prism,
        Category::Utilities,
        "1.4",
        22,
        "Archive and extract files from the menu bar or Finder.",
        "A small macOS archiver for 7z, ZIP, TAR, GZ and more, with password and split-volume options. Prism maps its file promises onto the LoOS file broker.",
        "com.aone.keka",
        "MIT",
        "archive zip 7z extract compress macos",
        0xFFFF_9A76,
    ),
    app(
        "coteditor.coteditor.macos",
        "CotEditor",
        "CotEditor Project",
        Source::MacOs,
        Runtime::Prism,
        Category::Development,
        "5.0",
        14,
        "A light macOS text editor with syntax modes and a clean UI.",
        "A native macOS editor for plain text, scripts and config files, with syntax highlighting, find and replace and a document outline. It runs through Prism and opens LoOS paths directly.",
        "com.coteditor.CotEditor",
        "Apache-2.0",
        "text editor code macos syntax",
        0xFF9B_D3FF,
    ),
    app(
        "stats.stats.macos",
        "Stats",
        "exelban",
        Source::MacOs,
        Runtime::Prism,
        Category::System,
        "2.11",
        18,
        "CPU, memory, disk and network in the menu bar.",
        "A compact macOS system monitor with menu-bar modules for CPU, memory, disk, network and battery. The Prism port reads the same LoOS counters as Task Manager.",
        "eu.exelban.Stats",
        "MIT",
        "system monitor cpu memory disk network macos",
        0xFF7B_E0A3,
    ),
    app(
        "alttab.alttab.macos",
        "AltTab",
        "lwouis",
        Source::MacOs,
        Runtime::Prism,
        Category::Utilities,
        "7.0",
        12,
        "A window switcher with previews, not just icons.",
        "Brings the macOS window switcher to the desktop: thumbnails, app badges and fast keyboard switching. Prism exposes the same window list the LoOS switcher already builds.",
        "com.lwouis.alt-tab",
        "MIT",
        "window switcher alt tab previews macos",
        0xFFFF_C86B,
    ),
];

/// Finds an entry by its stable id.
pub fn by_id(id: &str) -> Option<&'static CatalogApp> {
    CATALOG.iter().find(|a| a.id == id)
}

/// Number of apps per source in the full catalog.
pub fn source_count(source: Source) -> usize {
    CATALOG.iter().filter(|a| a.source == source).count()
}

/// Number of apps per category in the full catalog.
pub fn category_count(category: Category) -> usize {
    CATALOG.iter().filter(|a| a.category == category).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_all_four_worlds() {
        for s in Source::ALL {
            assert!(source_count(s) >= 4, "{} needs a real shelf", s.label());
        }
        assert!(CATALOG.len() >= 30, "the store should feel stocked");
    }

    #[test]
    fn ids_are_unique_and_stable() {
        for (i, a) in CATALOG.iter().enumerate() {
            assert!(!a.id.is_empty());
            assert!(CATALOG[i + 1..].iter().all(|b| b.id != a.id), "duplicate id {}", a.id);
            assert_eq!(by_id(a.id).map(|b| b.id), Some(a.id));
        }
    }

    #[test]
    fn native_entries_are_launchable_and_preinstalled() {
        for a in CATALOG.iter().filter(|a| a.source == Source::Loos) {
            assert!(a.preinstalled);
            assert!(a.launch.is_some(), "{} needs a launch target", a.name);
            assert_eq!(a.size_mb, 0);
        }
    }

    #[test]
    fn every_source_runtime_matches() {
        for a in CATALOG {
            match a.source {
                Source::Windows => assert!(matches!(a.runtime, Runtime::Wine | Runtime::Win32)),
                Source::Linux => assert!(matches!(a.runtime, Runtime::LinuxElf | Runtime::Snap | Runtime::Flatpak)),
                Source::MacOs => assert_eq!(a.runtime, Runtime::Prism),
                Source::Loos => assert_eq!(a.runtime, Runtime::Native),
            }
        }
    }
}
