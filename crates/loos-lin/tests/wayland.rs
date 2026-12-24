use loos_lin::mem::PageBuf;
use loos_lin::wayland::{Error, Server, SharedFd};
use std::cell::RefCell;
use std::rc::Rc;

fn req(object: u32, opcode: u16, mut body: Vec<u8>) -> Vec<u8> {
    let size = (body.len() + 8) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(&object.to_ne_bytes());
    out.extend_from_slice(&((size << 16) | opcode as u32).to_ne_bytes());
    out.append(&mut body);
    out
}

fn u32s(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_ne_bytes()).collect()
}

fn string(s: &str) -> Vec<u8> {
    let mut b = ((s.len() + 1) as u32).to_ne_bytes().to_vec();
    b.extend_from_slice(s.as_bytes());
    b.push(0);
    while b.len() % 4 != 0 {
        b.push(0);
    }
    b
}

/// Decoded events: (object, opcode, body).
fn events(server: &mut Server) -> Vec<(u32, u16, Vec<u8>)> {
    let e = server.take_events();
    let mut out = Vec::new();
    let mut off = 0;
    while off < e.len() {
        let obj = u32::from_ne_bytes(e[off..off + 4].try_into().unwrap());
        let w = u32::from_ne_bytes(e[off + 4..off + 8].try_into().unwrap());
        let size = (w >> 16) as usize;
        out.push((obj, (w & 0xffff) as u16, e[off + 8..off + size].to_vec()));
        off += size;
    }
    out
}

fn bind(server: &mut Server, iface: &str, version: u32, id: u32) {
    let name = server.globals().iter().find(|g| g.interface == iface).unwrap().name;
    let mut b = u32s(&[name]);
    b.extend(string(iface));
    b.extend(u32s(&[version, id]));
    server.receive(&req(2, 0, b)).unwrap();
}

fn connected() -> Server {
    let mut s = Server::new();
    s.receive(&req(1, 1, u32s(&[2]))).unwrap();
    s.take_events();
    s
}

#[test]
fn registry_advertises_desktop_globals() {
    let mut server = Server::new();
    server.receive(&req(1, 1, u32s(&[2]))).unwrap();
    let ev = server.take_events();
    for name in ["wl_compositor", "wl_subcompositor", "wl_shm", "wl_seat", "wl_output", "xdg_wm_base", "wl_data_device_manager"] {
        let needle = format!("{name}\0");
        assert!(ev.windows(needle.len()).any(|w| w == needle.as_bytes()), "{name} missing");
    }
}

#[test]
fn toplevel_configures_and_destroy_recycles_ids() {
    let mut s = connected();
    bind(&mut s, "wl_compositor", 5, 10);
    bind(&mut s, "xdg_wm_base", 5, 11);
    s.receive(&req(10, 0, u32s(&[12]))).unwrap(); // surface
    s.receive(&req(11, 2, u32s(&[13, 12]))).unwrap(); // xdg_surface
    s.take_events();
    s.receive(&req(13, 1, u32s(&[14]))).unwrap(); // toplevel
    assert!(!events(&mut s).iter().any(|e| e.0 == 14 && e.1 == 0), "no configure before the initial commit");
    s.receive(&req(12, 6, vec![])).unwrap(); // initial commit (no buffer)
    let ev = events(&mut s);
    let cfg = ev.iter().find(|e| e.0 == 14 && e.1 == 0).expect("xdg_toplevel.configure");
    assert_eq!(&cfg.2[..8], &u32s(&[0, 0])[..], "0x0 lets the client pick its size");
    assert!(ev.iter().any(|e| e.0 == 13 && e.1 == 0), "xdg_surface.configure");
    assert!(!ev.iter().any(|e| e.0 == 14 && e.1 == 1), "must not ask the new window to close");
    let mut title = Vec::new();
    title.extend(string("Demo"));
    s.receive(&req(14, 2, title)).unwrap();
    s.receive(&req(14, 0, vec![])).unwrap(); // destroy toplevel
    let ev = events(&mut s);
    assert!(ev.contains(&(1, 1, u32s(&[14]))), "wl_display.delete_id");
    assert_eq!(s.take_closed(), vec![12]);
    // the id is reusable after delete_id
    s.receive(&req(13, 1, u32s(&[14]))).unwrap();
}

#[test]
fn shm_pool_is_live_and_frames_crop_to_window_geometry() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    let mut pb = PageBuf::default();
    pb.write_at(0, &[0x33, 0x22, 0x11, 0xff, 0x66, 0x55, 0x44, 0xff]);
    let buf = Rc::new(RefCell::new(pb));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 8])), &[SharedFd { buf: buf.clone() }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 2, 1, 8, 0]))).unwrap(); // 2x1 ARGB8888
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!(f[0].pixels(), vec![0xff112233, 0xff445566]);
    // The client draws again into the same mapping: the next commit shows it.
    buf.borrow_mut().write_at(0, &[0, 0, 0xff, 0xff]);
    s.receive(&req(41, 3, u32s(&[1, 0, 1, 1]))).unwrap(); // geometry: right pixel only
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!((f[0].width, f[0].height, f[0].pixels()), (1, 1, vec![0xff445566]));
}

#[test]
fn frame_callbacks_fire_after_presentation() {
    let mut s = connected();
    bind(&mut s, "wl_compositor", 5, 10);
    s.receive(&req(10, 0, u32s(&[11]))).unwrap();
    s.take_events();
    s.receive(&req(11, 3, u32s(&[12]))).unwrap();
    s.receive(&req(11, 6, vec![])).unwrap();
    assert!(!events(&mut s).iter().any(|e| e.0 == 12), "not before presentation");
    s.frames_presented(1234);
    let ev = events(&mut s);
    assert!(ev.contains(&(12, 0, u32s(&[1234]))));
    assert!(ev.contains(&(1, 1, u32s(&[12]))));
}

#[test]
fn pending_frame_callbacks_are_reported_until_presented() {
    // A vsync-paced client (Firefox) blocks on this: the host must be able to tell
    // "a callback is owed" apart from "nothing is happening", even when the commit
    // carried no new buffer and produced no frame to present.
    let mut s = connected();
    bind(&mut s, "wl_compositor", 5, 10);
    s.receive(&req(10, 0, u32s(&[11]))).unwrap();
    s.take_events();
    assert!(!s.has_pending_frame_callbacks());
    s.receive(&req(11, 3, u32s(&[12]))).unwrap();
    assert!(s.has_pending_frame_callbacks(), "requested: a presentation tick is already owed");
    s.receive(&req(11, 6, vec![])).unwrap();
    assert!(s.has_pending_frame_callbacks(), "committed: a presentation tick is owed");
    assert!(s.take_frames().is_empty(), "no buffer, so no frame");
    s.frames_presented(2000);
    assert!(!s.has_pending_frame_callbacks());
    let ev = events(&mut s);
    assert!(ev.contains(&(12, 0, u32s(&[2000]))));
    // Vsync pacing (Firefox/WebRender): request first, draw+commit only after the callback.
    // The tick must still answer it, or the paint transaction deadlocks waiting for a commit
    // that the callback itself was supposed to trigger.
    s.receive(&req(11, 3, u32s(&[13]))).unwrap();
    assert!(s.has_pending_frame_callbacks());
    s.frames_presented(2016);
    assert!(!s.has_pending_frame_callbacks());
    let ev = events(&mut s);
    assert!(ev.contains(&(13, 0, u32s(&[2016]))), "uncommitted request answered at the tick");
}

#[test]
fn malformed_wire_is_rejected_without_partial_event() {
    let mut server = Server::new();
    assert_eq!(server.receive(&[1, 0, 0, 0, 7, 0, 0, 0]), Err(Error::Malformed));
    assert!(server.take_events().is_empty());
}

#[test]
fn subsurface_content_is_composited_into_its_window() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    bind(&mut s, "wl_subcompositor", 1, 50);
    // one pool: [window 2x1 fully transparent][content 1x1 opaque red]
    let mut pb = PageBuf::default();
    pb.write_at(0, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]);
    let buf = Rc::new(RefCell::new(pb));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 12])), &[SharedFd { buf }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 2, 1, 8, 0]))).unwrap(); // window buffer
    s.receive(&req(20, 0, u32s(&[22, 8, 1, 1, 4, 0]))).unwrap(); // content buffer
    s.receive(&req(30, 0, u32s(&[31]))).unwrap(); // window surface
    s.receive(&req(30, 0, u32s(&[32]))).unwrap(); // content surface
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    s.receive(&req(50, 1, u32s(&[51, 32, 31]))).unwrap(); // get_subsurface(content -> window)
    s.receive(&req(51, 1, u32s(&[1, 0]))).unwrap(); // at x=1
    s.receive(&req(32, 1, u32s(&[22, 0, 0]))).unwrap();
    s.receive(&req(32, 6, vec![])).unwrap();
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!(f.len(), 1, "one frame per window");
    assert_eq!((f[0].surface, f[0].pixels()), (31, vec![0, 0xffff0000]), "transparent window with the red content on top at x=1");
}

#[test]
fn shown_surfaces_enter_the_output_once() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    bind(&mut s, "wl_output", 4, 60);
    let buf = Rc::new(RefCell::new(PageBuf::default()));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 4])), &[SharedFd { buf }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 1, 1, 4, 0]))).unwrap();
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    s.take_events();
    s.receive(&req(31, 6, vec![])).unwrap(); // no buffer yet: not on screen
    assert!(!events(&mut s).iter().any(|e| e.0 == 31 && e.1 == 0));
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    assert!(events(&mut s).contains(&(31, 0, u32s(&[60]))), "wl_surface.enter(output) once mapped");
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    assert!(!events(&mut s).iter().any(|e| e.0 == 31 && e.1 == 0), "only once");
    bind(&mut s, "wl_output", 4, 61); // an output bound later is entered too
    assert!(events(&mut s).contains(&(31, 0, u32s(&[61]))));
}

#[test]
fn maximize_and_fullscreen_configure_a_real_size() {
    // GTK lays out (and Firefox maps its content surface) on the size the compositor configures.
    let mut s = connected();
    s.work_area = (1000, 700);
    s.screen = (1024, 768);
    bind(&mut s, "wl_compositor", 5, 10);
    bind(&mut s, "xdg_wm_base", 5, 11);
    s.receive(&req(10, 0, u32s(&[12]))).unwrap();
    s.receive(&req(11, 2, u32s(&[13, 12]))).unwrap();
    s.receive(&req(13, 1, u32s(&[14]))).unwrap();
    s.receive(&req(12, 6, vec![])).unwrap(); // initial commit
    s.take_events();
    let cfg = |s: &mut Server| {
        let ev = events(s);
        assert!(ev.iter().any(|e| e.0 == 13 && e.1 == 0), "xdg_surface.configure follows");
        ev.into_iter().find(|e| e.0 == 14 && e.1 == 0).expect("xdg_toplevel.configure").2
    };
    s.receive(&req(14, 9, vec![])).unwrap(); // set_maximized
    assert_eq!(cfg(&mut s), u32s(&[1000, 700, 8, 1, 4]), "work area, maximized + activated");
    s.receive(&req(14, 10, vec![])).unwrap(); // unset_maximized
    assert_eq!(cfg(&mut s), u32s(&[0, 0, 20, 4, 5, 6, 7, 8]), "activated + tiled on all sides: no shadow, no round corners");
    s.receive(&req(14, 11, u32s(&[0]))).unwrap(); // set_fullscreen(nil)
    assert_eq!(cfg(&mut s), u32s(&[1024, 768, 8, 2, 4]));
}

#[test]
fn buffers_are_released_once_copied_on_commit() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    let buf = Rc::new(RefCell::new(PageBuf::default()));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 8])), &[SharedFd { buf }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 1, 1, 4, 0]))).unwrap(); // buffer A
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.take_events();
    let released = |s: &mut Server, b: u32| events(s).iter().filter(|e| e.0 == b && e.1 == 0).count();
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    assert_eq!(released(&mut s, 21), 0, "attached, not yet committed: still the client's to fill");
    s.receive(&req(31, 6, vec![])).unwrap();
    assert_eq!(released(&mut s, 21), 1, "commit copied A: released at once");
    s.receive(&req(31, 6, vec![])).unwrap(); // commit without a new buffer reuses the copy
    s.receive(&req(31, 0, vec![])).unwrap(); // surface destroyed
    assert_eq!(released(&mut s, 21), 0, "never released twice");
}

/// wp_viewporter is required by Wine's Wayland driver (it refuses to start without it): a viewport's
/// destination size scales the buffer, its source rectangle crops it, and destroying it restores the buffer.
#[test]
fn viewport_scales_and_crops_the_committed_buffer() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    bind(&mut s, "wp_viewporter", 1, 50);
    let mut pb = PageBuf::default();
    pb.write_at(0, &[1, 0, 0, 0xff, 2, 0, 0, 0xff]); // 2x1: 0xff000001, 0xff000002
    let buf = Rc::new(RefCell::new(pb));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 8])), &[SharedFd { buf }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 2, 1, 8, 0]))).unwrap();
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    s.receive(&req(50, 1, u32s(&[51, 31]))).unwrap(); // get_viewport
    s.receive(&req(51, 2, u32s(&[4, 2]))).unwrap(); // destination 4x2
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!((f[0].width, f[0].height), (4, 2));
    assert_eq!(f[0].pixels(), vec![0xff000001, 0xff000001, 0xff000002, 0xff000002, 0xff000001, 0xff000001, 0xff000002, 0xff000002]);
    // Source: the right pixel only (wl_fixed), destination unset.
    s.receive(&req(51, 2, u32s(&[u32::MAX, u32::MAX]))).unwrap();
    s.receive(&req(51, 1, u32s(&[256, 0, 256, 256]))).unwrap();
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!((f[0].width, f[0].height, f[0].pixels()), (1, 1, vec![0xff000002]));
    // Destroyed: the buffer as it is.
    s.receive(&req(51, 0, vec![])).unwrap();
    s.receive(&req(31, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    assert_eq!(s.take_frames()[0].width, 2);
}

#[test]
fn xdg_activation_issues_token_and_reports_activation() {
    let mut s = connected();
    bind(&mut s, "wl_compositor", 5, 10);
    bind(&mut s, "xdg_activation_v1", 1, 20);
    s.receive(&req(10, 0, u32s(&[11]))).unwrap(); // surface 11
    s.receive(&req(20, 1, u32s(&[21]))).unwrap(); // get_activation_token
    s.receive(&req(21, 2, u32s(&[11]))).unwrap(); // set_surface
    s.receive(&req(21, 3, vec![])).unwrap(); // commit
    let done = events(&mut s).into_iter().find(|e| e.0 == 21 && e.1 == 0).expect("token done event");
    let len = u32::from_ne_bytes(done.2[0..4].try_into().unwrap()) as usize;
    let token = std::str::from_utf8(&done.2[4..4 + len - 1]).unwrap().to_string();
    assert!(!token.is_empty());
    let mut b = string(&token);
    b.extend(u32s(&[11]));
    s.receive(&req(20, 2, b)).unwrap(); // activate(token, surface)
    assert_eq!(s.take_activations(), vec![11]);
    s.receive(&req(21, 4, vec![])).unwrap(); // token destroy
}

#[test]
fn popups_are_configured_at_their_positioner_place_and_report_it_with_the_frame() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    let buf = Rc::new(RefCell::new(PageBuf::default()));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 4 * 4])), &[SharedFd { buf }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 2, 2, 8, 0]))).unwrap();
    // parent toplevel on surface 31
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    // positioner: 120x80 menu under a button at (10, 0, 100, 30), anchor bottom-left, gravity bottom-right, flip_y
    s.receive(&req(40, 1, u32s(&[50]))).unwrap();
    s.receive(&req(50, 1, u32s(&[120, 80]))).unwrap();
    s.receive(&req(50, 2, u32s(&[10, 0, 100, 30]))).unwrap();
    s.receive(&req(50, 3, u32s(&[6]))).unwrap();
    s.receive(&req(50, 4, u32s(&[8]))).unwrap();
    s.receive(&req(50, 5, u32s(&[8]))).unwrap();
    // popup surface 61 -> xdg_surface 62 -> popup 63 (parent 41)
    s.receive(&req(30, 0, u32s(&[61]))).unwrap();
    s.receive(&req(40, 2, u32s(&[62, 61]))).unwrap();
    s.take_events();
    s.receive(&req(62, 2, u32s(&[63, 41, 50]))).unwrap();
    let ev = events(&mut s);
    assert!(ev.contains(&(63, 0, u32s(&[10, 30, 120, 80]))), "xdg_popup.configure at the anchor: {ev:?}");
    s.receive(&req(61, 1, u32s(&[21, 0, 0]))).unwrap();
    s.receive(&req(61, 6, vec![])).unwrap();
    let f = s.take_frames();
    let p = f.iter().find(|f| f.surface == 61).unwrap().placed.expect("placement");
    assert_eq!((p.parent, p.x, p.y, p.flip_y, p.adjust), (31, 10, 30, -80, 8));
    // reposition: repositioned(token) then a new configure
    s.receive(&req(50, 6, u32s(&[5, 5]))).unwrap();
    s.receive(&req(63, 2, u32s(&[50, 77]))).unwrap();
    let ev = events(&mut s);
    assert!(ev.contains(&(63, 2, u32s(&[77]))));
    assert!(ev.contains(&(63, 0, u32s(&[15, 35, 120, 80]))));
}

#[test]
fn clipboard_text_flows_both_ways_through_pipes() {
    use loos_lin::wayland::{InFd, OutFd};
    let mut s = connected();
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "wl_seat", 7, 31);
    bind(&mut s, "wl_data_device_manager", 3, 32);
    s.receive(&req(31, 1, u32s(&[33]))).unwrap(); // keyboard
    s.receive(&req(32, 1, u32s(&[34, 31]))).unwrap(); // data device
    s.receive(&req(30, 0, u32s(&[40]))).unwrap(); // a surface
    s.keyboard_focus(40);
    s.take_events();
    s.take_out_fds();
    // paste: the desktop has text; the focused client gets an offer and asks for it through a pipe
    s.set_clipboard(Some(b"hello".to_vec()), false);
    let ev = events(&mut s);
    let offer = ev.iter().find(|e| e.0 == 34 && e.1 == 0).map(|e| u32::from_ne_bytes(e.2[..4].try_into().unwrap())).expect("data_offer");
    assert!(ev.iter().any(|e| e.0 == offer && e.1 == 0 && e.2.windows(24).any(|w| w == b"text/plain;charset=utf-8")));
    assert!(ev.contains(&(34, 5, u32s(&[offer]))), "selection");
    let mut b = string("text/plain;charset=utf-8");
    let _ = &mut b;
    s.receive_with(&req(offer, 1, b), vec![InFd::Pipe(9)]).unwrap();
    assert_eq!(s.take_clip_writes(), vec![(9, b"hello".to_vec())]);
    // copy: the client sets a selection; LoOS asks for the text with a pipe
    s.receive(&req(32, 0, u32s(&[50]))).unwrap(); // data source
    s.receive(&req(50, 0, string("text/html"))).unwrap();
    s.receive(&req(50, 0, string("UTF8_STRING"))).unwrap();
    s.take_events();
    s.receive(&req(34, 1, u32s(&[50, 7]))).unwrap();
    let ev = events(&mut s);
    assert!(ev.iter().any(|e| e.0 == 50 && e.1 == 1 && e.2.windows(11).any(|w| w == b"UTF8_STRING")), "send(UTF8_STRING, fd)");
    assert!(matches!(s.take_out_fds()[..], [OutFd::Pipe(_)]));
    // another program's copy replaces it: this source is cancelled
    s.set_clipboard(Some(b"other".to_vec()), false);
    assert!(events(&mut s).iter().any(|e| e.0 == 50 && e.1 == 2), "cancelled");
}

#[test]
fn relative_pointer_and_lock_capture_game_motion() {
    let mut s = connected();
    bind(&mut s, "wl_seat", 7, 10);
    s.receive(&req(10, 0, u32s(&[11]))).unwrap(); // wl_seat.get_pointer
    bind(&mut s, "wl_compositor", 5, 20);
    s.receive(&req(20, 0, u32s(&[21]))).unwrap(); // wl_compositor.create_surface
    s.pointer_motion(21, 10, 10, 1);
    s.take_events();
    bind(&mut s, "zwp_relative_pointer_manager_v1", 1, 30);
    s.receive(&req(30, 1, u32s(&[31, 11]))).unwrap(); // get_relative_pointer
    bind(&mut s, "zwp_pointer_constraints_v1", 1, 40);
    s.receive(&req(40, 1, u32s(&[41, 21, 11, 0, 1]))).unwrap(); // lock_pointer
    assert!(events(&mut s).iter().any(|e| e.0 == 41 && e.1 == 0), "locked event");
    assert_eq!(s.captured(), Some(21));
    s.pointer_motion(21, 15, 12, 2);
    let ev = events(&mut s);
    let rel = ev.iter().find(|e| e.0 == 31 && e.1 == 0).expect("relative_motion event");
    let w: Vec<u32> = rel.2.chunks(4).map(|c| u32::from_ne_bytes(c.try_into().unwrap())).collect();
    assert_eq!((w[2] as i32, w[3] as i32), (5 * 256, 2 * 256), "delta in 24.8 fixed point");
    assert!(!ev.iter().any(|e| e.0 == 11 && e.1 == 2), "no absolute wl_pointer.motion while locked");
    // Destroying the constraint releases the pointer: absolute motion flows again.
    s.receive(&req(41, 0, vec![])).unwrap();
    assert_eq!(s.captured(), None);
    s.take_events();
    s.pointer_motion(21, 18, 14, 3);
    assert!(events(&mut s).iter().any(|e| e.0 == 11 && e.1 == 2), "absolute motion after unlock");
}

/// A client that says what it changed costs that much: only those rows are copied, whatever else is in its buffer.
#[test]
fn only_damaged_pixels_are_copied_and_subsurfaces_move_them() {
    let mut s = connected();
    bind(&mut s, "wl_shm", 1, 10);
    bind(&mut s, "wl_compositor", 5, 30);
    bind(&mut s, "xdg_wm_base", 5, 40);
    bind(&mut s, "wl_subcompositor", 1, 50);
    let px = |v: &[u32]| v.iter().flat_map(|p| p.to_le_bytes()).collect::<Vec<u8>>();
    let mut pb = PageBuf::default();
    pb.write_at(0, &px(&[0xff00_0001; 16]));
    let buf = Rc::new(RefCell::new(pb));
    s.receive_with_fds(&req(10, 0, u32s(&[20, 4096])), &[SharedFd { buf: buf.clone() }]).unwrap();
    s.receive(&req(20, 0, u32s(&[21, 0, 4, 4, 16, 0]))).unwrap(); // 4x4
    s.receive(&req(20, 0, u32s(&[22, 256, 2, 1, 8, 0]))).unwrap(); // 2x1
    s.receive(&req(30, 0, u32s(&[31]))).unwrap();
    s.receive(&req(40, 2, u32s(&[41, 31]))).unwrap();
    s.receive(&req(41, 1, u32s(&[42]))).unwrap();
    let commit = |s: &mut Server, surface: u32, buffer: u32, damage: Option<[u32; 4]>| {
        s.receive(&req(surface, 1, u32s(&[buffer, 0, 0]))).unwrap();
        if let Some(d) = damage {
            s.receive(&req(surface, 9, u32s(&d))).unwrap();
        }
        s.receive(&req(surface, 6, vec![])).unwrap();
    };
    commit(&mut s, 31, 21, Some([0, 0, u32::MAX >> 1, u32::MAX >> 1]));
    let f = s.take_frames();
    assert_eq!((f[0].area, f[0].pixels().len()), ((0, 0, 4, 4), 16));
    assert!(!s.has_news() && s.take_frames().is_empty());

    buf.borrow_mut().write_at(0, &px(&[0xff00_0002; 16]));
    commit(&mut s, 31, 21, Some([1, 2, 2, 1]));
    commit(&mut s, 31, 21, Some([1, 3, 1, 9])); // two commits, one frame
    let f = s.take_frames();
    assert_eq!((f.len(), f[0].width, f[0].area), (1, 4, (1, 2, 2, 2)));
    assert_eq!(f[0].pixels(), [0xff00_0002, 0xff00_0002, 0xff00_0002, 0xff00_0001], "what was not said to have changed is not copied");

    // A subsurface at (2, 1): its damage is where it is in the window.
    s.receive(&req(30, 0, u32s(&[32]))).unwrap();
    s.receive(&req(50, 1, u32s(&[51, 32, 31]))).unwrap();
    s.receive(&req(51, 1, u32s(&[2, 1]))).unwrap();
    buf.borrow_mut().write_at(256, &px(&[0xff00_0003, 0xff00_0004]));
    commit(&mut s, 32, 22, None);
    s.receive(&req(31, 6, vec![])).unwrap();
    assert_eq!(s.take_frames()[0].area, (0, 0, 4, 4), "a new subsurface: all of it");
    buf.borrow_mut().write_at(256, &px(&[0xff00_0005, 0xff00_0006]));
    commit(&mut s, 32, 22, Some([1, 0, 1, 1]));
    let f = s.take_frames();
    assert_eq!((f[0].area, &f[0].pixels()[..]), ((3, 1, 1, 1), &[0xff00_0006][..]));
    // Moving it shows what was below; a commit without news shows nothing.
    s.receive(&req(51, 1, u32s(&[0, 0]))).unwrap();
    s.receive(&req(31, 6, vec![])).unwrap();
    let f = s.take_frames();
    assert_eq!((f[0].area, f[0].pixels()[0], f[0].pixels()[7]), ((0, 0, 4, 4), 0xff00_0003, 0xff00_0001));
    s.receive(&req(31, 6, vec![])).unwrap();
    assert!(s.take_frames().is_empty());
    s.redraw(31);
    assert_eq!(s.take_frames()[0].area, (0, 0, 4, 4));

    // A viewport of the buffer's own size changes nothing about that.
    bind(&mut s, "wp_viewporter", 1, 60);
    s.receive(&req(60, 1, u32s(&[61, 31]))).unwrap();
    s.receive(&req(61, 2, u32s(&[4, 4]))).unwrap();
    commit(&mut s, 31, 21, Some([2, 3, 1, 1]));
    assert_eq!(s.take_frames()[0].area, (2, 3, 1, 1));
}
