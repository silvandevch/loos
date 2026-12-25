//! Renders the desktop headlessly to PPM files, one per Look, for review and docs.
//! `cargo run -p loos-shell --example snap -- <out-dir> [width height]`
//! Output: `<out-dir>/<look-id>.ppm` (desktop with Files, Task Manager and Settings > Looks open).
//! With `--setup`: every page of the setup wizard and the sign-in screen instead.
use loos_shell::desktop::Desktop;
use loos_shell::installer::*;
use loos_shell::session::{accounts_init_core, create, ShellAccounts};
use loos_shell::look::LOOKS;
use std::ffi::{c_char, c_void};
use std::io::Write;

unsafe extern "C" fn alloc(bytes: usize, _aux: *mut c_void) -> *mut c_void {
    let mut v = vec![0u32; bytes / 4];
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p as *mut c_void
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let out = a.get(1).map(String::as_str).unwrap_or(".");
    let (w, h): (i32, i32) = (a.get(2).and_then(|s| s.parse().ok()).unwrap_or(1280), a.get(3).and_then(|s| s.parse().ok()).unwrap_or(720));
    std::fs::create_dir_all(out).unwrap();
    if a.iter().any(|x| x == "--setup") {
        setup(out, w, h);
        return;
    }
    let mut back = vec![0u32; (w * h) as usize];
    let mut d = Desktop::boxed();
    assert!(d.init(back.as_mut_ptr(), w, h, 0, alloc, std::ptr::null_mut()));
    // The desktop starts bare; the review shots show Files, Task Manager and Settings open.
    for slot in [0, 2, 1] {
        d.open(slot);
    }
    let save = |back: &[u32], path: &str| {
        let mut f = std::fs::File::create(path).unwrap();
        write!(f, "P6\n{w} {h}\n255\n").unwrap();
        let rgb: Vec<u8> = back.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
        f.write_all(&rgb).unwrap();
        println!("{path}");
    };
    if a.iter().any(|x| x == "--store") {
        // The App Store fills the canvas; select a Windows app so the source rail, cards and
        // the cross-platform detail panel all appear in the review shot.
        for slot in [0, 1, 2] {
            d.aw[slot].close();
        }
        d.open(7);
        if !d.app[7].is_null() {
            let store = d.app[7] as *mut loos_shell::apps::store::StoreUi;
            // SAFETY: slot 7 is the Store after `open(7)`.
            unsafe {
                (*store).model.select(2);
                if a.iter().any(|x| x == "--updates") {
                    (*store).model.set_view(loos_store::View::Updates);
                }
            }
        }
        d.comp.toggle_maximize(d.aw[7].win);
        d.aw[7].dirty = true;
        for t in 0..4 {
            d.tick(1000 + t * 50, 9, 41);
            d.aw[7].dirty = true;
            d.render();
        }
        d.render_all();
        save(&back, &format!("{out}/{}.ppm", if a.iter().any(|x| x == "--updates") { "store-updates" } else { "store" }));
        return;
    }
    if a.iter().any(|x| x == "--hover") {
        // preview.ppm: the Files button's hover preview; layouts.ppm: snap layouts on a maximize button
        d.tick(1000, 9, 41);
        let btns = loos_shell::taskbar::buttons(&d.taskbar, &d.comp);
        let i = btns.iter().position(|b| b.count > 0).unwrap();
        let r = loos_shell::taskbar::button_rect(&d.taskbar, &d.comp, i as i32);
        d.pointer(r.x + r.w / 2 - d.mx, r.y + r.h / 2 - d.my, 0);
        d.tick(1100, 9, 41);
        d.tick(1600, 9, 41);
        d.render_all();
        save(&back, &format!("{out}/preview.ppm"));
        let win = d.comp.focus;
        let w = d.comp.get(win).copied().unwrap();
        let (bx, by) = (w.rect.x + w.rect.w - d.comp.m.button_w * 3 / 2, w.rect.y + d.comp.m.title_h / 2);
        d.pointer(bx - d.mx, by - d.my, 0);
        d.tick(2000, 9, 41);
        d.tick(2600, 9, 41);
        let z = (d.wm.layouts.x + 12 + 2 * 88 + 60, d.wm.layouts.y + 30);
        d.pointer(z.0 - d.mx, z.1 - d.my, 0);
        d.tick(2700, 9, 41);
        d.render_all();
        save(&back, &format!("{out}/layouts.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--dash") {
        // The chip bar with something in every part: desktop, dash pages, quick settings, and the other bar styles.
        use loos_shell::bar::{self, Cmd};
        let m = d.mem.as_mut().unwrap();
        m.audio = Some(loos_shell::backend::AudioState { volume: 64, muted: false, device: [0; 48] });
        m.power = Some(loos_shell::backend::PowerState { percent: 73, charging: false, on_ac: false, minutes: 142 });
        let mut s = loos_shell::backend::MediaState::EMPTY;
        let put = |dst: &mut [u8], t: &str| dst[..t.len()].copy_from_slice(t.as_bytes());
        put(&mut s.title, "Clair de Lune");
        put(&mut s.artist, "Claude Debussy");
        put(&mut s.app, "LoOS Music");
        (s.can_prev, s.can_next, s.pos_s, s.len_s, s.playing) = (true, true, 83, 301, true);
        m.media = Some(s);
        loos_shell::taskbar::set_date(&mut d.taskbar, 21, 8, 2026);
        let mut t = 1000;
        let mut shot = |d: &mut Desktop, name: &str| {
            for _ in 0..4 {
                t += 2100;
                d.tick(t, 9, 41);
                d.render();
            }
            let t0 = std::time::Instant::now();
            d.render_all();
            println!("{name}: full repaint {} us", t0.elapsed().as_micros());
            save(&back, &format!("{out}/{name}.ppm"));
        };
        shot(&mut d, "windows");
        d.key(b'd' as u32, b'd' as u32, loos_shell::compositor::MOD_SUPER, true);
        shot(&mut d, "desktop");
        for (page, name) in ["dash", "applets", "theming", "wallpapers"].into_iter().enumerate() {
            bar::toggle_dash(&mut d.taskbar, &mut d.comp, page as i32);
            shot(&mut d, name);
        }
        bar::close_panels(&mut d.taskbar, &mut d.comp);
        d.taskbar.flyout = 1;
        shot(&mut d, "quick");
        d.taskbar.flyout = 2;
        shot(&mut d, "calendar");
        d.taskbar.flyout = 0;
        for style in ["floating", "split"] {
            d.taskbar.ui.as_deref_mut().unwrap().push(Cmd::Set("ui.taskbar.style", style.into()));
            shot(&mut d, style);
        }
        d.taskbar.ui.as_deref_mut().unwrap().push(Cmd::Scheme(loos_shell::theme::counterpart(loos_shell::theme::TB_MOCHA, true)));
        bar::toggle_dash(&mut d.taskbar, &mut d.comp, loos_shell::dash::THEMING);
        shot(&mut d, "light");
        return;
    }
    if a.iter().any(|x| x == "--popups") {
        // popups.ppm: clipboard history (Super+V) with the volume indicator
        for t in [&b"https://loos.dev/docs/shell"[..], b"cargo +1.97.1 test -p loos-shell", b"Meeting notes\n- ship wallpapers\n- clipboard", b"42"] {
            loos_shell::clipboard::set(t);
        }
        loos_shell::clipboard::toggle_pin(2);
        d.tick(1000, 9, 41);
        d.key(b'v' as u32, b'v' as u32, loos_shell::compositor::MOD_SUPER, true);
        d.key(loos_shell::compositor::KEY_DOWN, 0, 0, true);
        d.key(loos_shell::compositor::KEY_UP, 0, loos_shell::compositor::MOD_CTRL | loos_shell::compositor::MOD_SUPER, true);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/popups.ppm"));
        return;
    }
    if let Some(i) = a.iter().position(|x| x == "--wall") {
        // wall.ppm: a picture wallpaper (`--wall <file>`), loaded through "Set as desktop background"
        let pic = std::fs::read(&a[i + 1]).unwrap();
        let m = d.mem.as_mut().unwrap();
        m.add_node("/home/user/Pictures", true, 0, 0, 0);
        assert!(m.put_file("/home/user/Pictures/wall.jpg", &pic));
        d.aw[1].close();
        d.aw[2].close();
        d.set_wallpaper_file(b"/home/user/Pictures/wall.jpg");
        d.tick(1000, 9, 41);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/wall.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--bright") {
        // bright.ppm: brightness lowered by key, with its indicator and Quick Settings; keys.ppm: the shortcut sheet
        use loos_shell::compositor::*;
        d.tick(1000, 9, 41);
        for _ in 0..3 { d.key(KEY_BRIGHTNESS_DOWN, 0, 0, true); }
        d.taskbar.flyout = 1;
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/bright.ppm"));
        d.taskbar.flyout = 0;
        d.set_brightness(100);
        d.key(b'/' as u32, b'/' as u32, MOD_SUPER, true);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/keys.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--media") {
        // media-none.ppm: the popup with no player; media.ppm: a playing session, play/pause hovered
        use loos_shell::compositor::*;
        d.tick(1000, 9, 41);
        d.key(KEY_PLAY_PAUSE, 0, 0, true);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/media-none.ppm"));
        let mut s = loos_shell::backend::MediaState::EMPTY;
        let put = |dst: &mut [u8], t: &str| dst[..t.len()].copy_from_slice(t.as_bytes());
        put(&mut s.title, "Clair de Lune (Suite bergamasque)");
        put(&mut s.artist, "Claude Debussy");
        put(&mut s.app, "LoOS Music");
        (s.can_prev, s.can_next, s.pos_s, s.len_s) = (true, true, 83, 301);
        d.mem.as_mut().unwrap().media = Some(s);
        d.key(KEY_PLAY_PAUSE, 0, 0, true);
        let b = loos_shell::media::button(&d.comp, 1);
        loos_shell::media::hover(&mut d.media, &mut d.comp, b.x + 5, b.y + 5);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/media.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--tray") {
        // tray.ppm: speaker and battery in the tray with Quick Settings open; tray-none.ppm: a desktop without either
        d.tick(1000, 9, 41);
        d.taskbar.flyout = 1;
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/tray-none.ppm"));
        let m = d.mem.as_mut().unwrap();
        m.audio = Some(loos_shell::backend::AudioState { volume: 64, muted: false, device: [0; 48] });
        m.power = Some(loos_shell::backend::PowerState { percent: 73, charging: false, on_ac: false, minutes: 142 });
        d.tick(4000, 9, 41);
        d.comp.damage_all();
        d.render_all();
        save(&back, &format!("{out}/tray.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--icons") {
        // icons.ppm: a selection box in progress; icons-rename.ppm: renaming Welcome.txt; icons-menu.ppm: an icon's menu
        for slot in [0, 1, 2] {
            d.aw[slot].close();
        }
        d.comp.focus = 0;
        d.tick(1000, 9, 41);
        let go = |d: &mut Desktop, x: i32, y: i32, b: u32| d.pointer(x - d.mx, y - d.my, b);
        go(&mut d, 150, 20, 0);
        go(&mut d, 150, 20, 1);
        go(&mut d, 30, 200, 1);
        d.render_all();
        save(&back, &format!("{out}/icons.ppm"));
        go(&mut d, 30, 200, 0);
        d.icons.sel = 3;
        d.key(loos_shell::compositor::KEY_F1 + 1, 0, 0, true);
        for ch in "Notes".chars() {
            d.key(ch as u32, ch as u32, 0, true);
        }
        d.render_all();
        save(&back, &format!("{out}/icons-rename.ppm"));
        d.key(b'/' as u32, b'/' as u32, 0, true);
        d.key(loos_shell::compositor::KEY_ENTER, 0, 0, true); // refused: shows a toast
        d.tick(1100, 9, 41);
        d.render_all();
        save(&back, &format!("{out}/toast.ppm"));
        d.key(loos_shell::compositor::KEY_ESC, 0, 0, true);
        go(&mut d, 50, 300, 0);
        go(&mut d, 50, 300, 2);
        go(&mut d, 50, 300, 0);
        d.render_all();
        save(&back, &format!("{out}/icons-menu.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--taskbar") {
        // start.ppm: Start with a sum typed and the power menu open; menu.ppm: a taskbar button's menu
        let r = loos_shell::launcher::rect(&d.comp);
        loos_shell::launcher::open(&mut d.launcher);
        for c in "12*7".chars() {
            loos_shell::launcher::char_event(&mut d.launcher, c as u32);
        }
        loos_shell::launcher::mouse(&mut d.launcher, &d.comp, r.x + r.w - 42, r.y + r.h - 28, true);
        d.comp.damage_all();
        d.tick(1000, 9, 41);
        d.render_all();
        save(&back, &format!("{out}/start.ppm"));
        loos_shell::launcher::close(&mut d.launcher);
        d.tick(1100, 9, 41);
        d.render_all();
        let t0 = std::time::Instant::now();
        d.open_desktop_menu(700, 300);
        d.render();
        println!("desktop menu open + repaint: {} us", t0.elapsed().as_micros());
        save(&back, &format!("{out}/menu.ppm"));
        let win = d.aw[1].win;
        let r = d.comp.get(win).unwrap().rect;
        d.open_window_menu(win, d.comp.logical(r.x) + 80, d.comp.logical(r.y) + 20);
        d.render_all();
        save(&back, &format!("{out}/window-menu.ppm"));
        return;
    }
    if a.iter().any(|x| x == "--pages") {
        // Settings maximized on each new page, other apps closed.
        d.aw[0].close();
        d.aw[2].close();
        d.comp.toggle_maximize(d.aw[1].win);
        for (n, pg) in [loos_shell::settings::PG_LOOKS, loos_shell::settings::PG_BEHAVIOR, loos_shell::settings::PG_PERSONALIZE].into_iter().enumerate() {
            d.settings.page = pg;
            d.aw[1].dirty = true;
            for t in 0..4 {
                d.tick(1000 + t * 50, 9, 41);
                d.render();
            }
            d.render_all();
            let path = format!("{out}/page{n}.ppm");
            let mut f = std::fs::File::create(&path).unwrap();
            write!(f, "P6\n{w} {h}\n255\n").unwrap();
            let mut rgb = Vec::new();
            for p in &back {
                rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
            }
            f.write_all(&rgb).unwrap();
            println!("{path}");
        }
        return;
    }
    for (i, l) in LOOKS.iter().enumerate() {
        let text = format!("ui.look={}\n", l.id);
        let _ = text;
        // Apply through the same path the Settings card uses.
        loos_shell::look::store_look(&d.be, l);
        loos_shell::settings::apply(&mut d.settings);
        d.settings.changes += 1;
        for t in 0..4 {
            d.tick(1000 + t * 50, 9, 41);
            d.render();
        }
        d.render_all();
        let path = format!("{out}/{i}-{}.ppm", l.id);
        let mut f = std::fs::File::create(&path).unwrap();
        write!(f, "P6\n{w} {h}\n255\n").unwrap();
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for p in &back {
            rgb.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8]);
        }
        f.write_all(&rgb).unwrap();
        println!("{path}");
    }
}

unsafe extern "C" fn disks(_: *mut c_void, out: *mut InstDisk, _: i32) -> i32 {
    let mut d = [InstDisk::EMPTY; 3];
    for (i, (name, model, gb)) in [("sda", "Samsung SSD 870", 500u64), ("sdb", "USB DISK 3.0", 16), ("nvme0n1", "WD Black SN850X", 1000)].iter().enumerate() {
        d[i].name[..name.len()].copy_from_slice(name.as_bytes());
        d[i].model[..model.len()].copy_from_slice(model.as_bytes());
        d[i].bytes = gb << 30;
        d[i].boot_media = i == 1;
    }
    unsafe { std::ptr::copy_nonoverlapping(d.as_ptr(), out, 3) };
    3
}
unsafe extern "C" fn step(_: *mut c_void, percent: *mut i32, msg: *mut c_char, _: usize, _: *mut c_char, _: usize) -> i32 {
    let m = b"Copying system files\0";
    unsafe {
        *percent = 58;
        std::ptr::copy_nonoverlapping(m.as_ptr() as *const c_char, msg, m.len());
    }
    0
}

fn save(back: &[u32], w: i32, h: i32, path: String) {
    let mut f = std::fs::File::create(&path).unwrap();
    write!(f, "P6\n{w} {h}\n255\n").unwrap();
    let rgb: Vec<u8> = back.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    f.write_all(&rgb).unwrap();
    println!("{path}");
}

fn setup(out: &str, w: i32, h: i32) {
    let be = ShellInstBackend { list_disks: Some(disks), begin: None, step: Some(step), reboot: None, user: std::ptr::null_mut() };
    let mut back = vec![0u32; (w * h) as usize];
    let mut d = Desktop::boxed();
    assert!(unsafe { d.init_installer(back.as_mut_ptr(), w, h, 0, alloc, std::ptr::null_mut(), &be) });
    let pages: [(&str, i32, bool); 11] = [
        ("0-welcome", IP_WELCOME, false),
        ("1-look", IP_LOOK, false),
        ("1-look-light", IP_LOOK, true),
        ("2-disk", IP_DISK, false),
        ("3-account", IP_ACCOUNT, false),
        ("4-privacy", IP_PRIVACY, false),
        ("5-review", IP_REVIEW, false),
        ("5-review-light", IP_REVIEW, true),
        ("6-install", IP_INSTALL, false),
        ("7-done", IP_DONE, false),
        ("8-error", IP_ERROR, false),
    ];
    for (i, (name, page, light)) in pages.into_iter().enumerate() {
        let s = &mut d.installer;
        s.page = page;
        s.light = light;
        if page == IP_DISK {
            s.ndisks = unsafe { disks(std::ptr::null_mut(), s.disks.as_mut_ptr(), 8) };
            s.sel_disk = 0;
        }
        if page >= IP_ACCOUNT {
            s.display[..12].copy_from_slice(b"Ada Lovelace");
            s.user[..3].copy_from_slice(b"ada");
            s.pw[..11].copy_from_slice(b"horse9stapl");
            s.pw2[..5].copy_from_slice(b"horse");
            s.err[..34].copy_from_slice(b"Write error on the target disk.\0\0\0");
        }
        d.aw_installer.dirty = true;
        d.tick(2000 + i as u32 * 100, 9, 41);
        if page == IP_INSTALL {
            d.tick(2000 + i as u32 * 100 + 16, 9, 41); // the second frame shows the first step's progress
        }
        d.render_all();
        save(&back, w, h, format!("{out}/{name}.ppm"));
    }
    let mut accounts = vec![0u8; 4096];
    let mut db: Box<ShellAccounts> = unsafe { Box::new(std::mem::zeroed()) };
    accounts_init_core(&mut db, 1000);
    for (name, display) in [(b"ada".as_slice(), b"Ada Lovelace".as_slice()), (b"grace", b"Grace Hopper")] {
        assert!(create(&mut db, name, display, b"horse9staple", [7u8; 16].as_ptr(), true));
    }
    let n = loos_shell::session::save(&db, accounts.as_mut_ptr(), accounts.len());
    assert!(n > 0);
    let mut d = Desktop::boxed();
    assert!(unsafe { d.init_login(back.as_mut_ptr(), w, h, 0, alloc, std::ptr::null_mut(), accounts.as_ptr() as *const c_char, 1000) });
    d.tick(5000, 9, 41);
    d.render_all();
    save(&back, w, h, format!("{out}/9-login.ppm"));
}
