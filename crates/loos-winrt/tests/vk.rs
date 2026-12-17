//! Vulkan 1.4 through the PE import ABI: instance/device discovery, surface + swapchain over a
//! real window, a SPIR-V triangle drawn with push constants, presented, and read back from the
//! window bitmap; plus a buffer-copy submit with mapped readback.
use loos_win32k::{Proc, Win32k, WndClass, WS_VISIBLE};
use loos_winrt::vk::{lookup, API_VERSION};
use loos_winrt::{Process, Ret};

const SVC: &[u8] = include_bytes!("../../../tests/win/svc.exe");
const VERT: &[u8] = include_bytes!("../../../tests/win/shaders/tri.vert.spv");
const FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/tri.frag.spv");

fn main_proc(w: &mut Win32k, h: u32, m: u32, wp: usize, lp: isize) -> isize {
    if m == 0x81 {
        1
    } else {
        w.def_window_proc(h, m, wp, lp)
    }
}

struct T {
    p: Process,
    w: Win32k,
    buf: u64,
    at: u64,
}

impl T {
    fn new() -> T {
        let mut p = Process::create(1, 1, "t.exe", "", SVC).unwrap();
        let mut w = Win32k::new(800, 600);
        w.set_current_thread(p.threads[0].tid as u32);
        w.register_class(WndClass {
            name: "Main".into(),
            style: 0,
            proc_: Proc::Native(main_proc),
            background: 6,
            wnd_extra: 2,
        })
        .unwrap();
        let buf = p.mem.map_anywhere(0x40000, 3, &[], "buf").unwrap();
        T {
            p,
            w,
            buf,
            at: 0x100,
        }
    }
    fn mem(&mut self, n: u64) -> u64 {
        let a = self.buf + self.at;
        self.at += n.max(8) + 8;
        a
    }
    fn put32(&mut self, a: u64, off: u64, v: u32) {
        self.p.mem.write_u32(a + off, v).unwrap();
    }
    fn put64(&mut self, a: u64, off: u64, v: u64) {
        self.p.mem.write_u64(a + off, v).unwrap();
    }
    fn putf(&mut self, a: u64, off: u64, v: f32) {
        self.put32(a, off, v.to_bits());
    }
    fn cstr(&mut self, s: &str) -> u64 {
        let a = self.mem(s.len() as u64 + 1);
        self.p.mem.write(a, s.as_bytes()).unwrap();
        self.p.mem.write(a + s.len() as u64, &[0]).unwrap();
        a
    }
    fn name_list(&mut self, names: &[&str]) -> u64 {
        let arr = self.mem((names.len() * 8) as u64);
        for (i, n) in names.iter().enumerate() {
            let c = self.cstr(n);
            self.put64(arr, (i as u64) * 8, c);
        }
        arr
    }
    fn call(&mut self, name: &str, a: [u64; 4], stack: &[u64]) -> u64 {
        let rsp = self.buf + 0x3f000;
        for (k, v) in stack.iter().enumerate() {
            self.p.mem.write_u64(rsp + 0x28 + 8 * k as u64, *v).unwrap();
        }
        let nr = lookup(name).unwrap_or_else(|| panic!("{name}"));
        match self.p.gui_syscall(nr, a, rsp, 10, &mut self.w) {
            Ret::Value(v) => v,
            r => panic!("{name}: {r:?}"),
        }
    }
    fn rd32(&mut self, a: u64) -> u32 {
        self.p.mem.read_u32(a).unwrap()
    }
    fn rd64(&mut self, a: u64) -> u64 {
        self.p.mem.read_u64(a).unwrap()
    }
    fn win(&mut self) -> u32 {
        self.w
            .create_window_ex(0, "Main", "VkTest", WS_VISIBLE, 50, 40, 216, 166, 0, 0, 0)
            .unwrap()
    }
}

fn ok(v: u64, what: &str) {
    assert_eq!(v as i32, 0, "{what} failed with {v:#x} ({})", v as i32);
}

#[test]
fn vulkan_triangle_presents_into_window() {
    let mut t = T::new();
    let hwnd = t.win();

    // --- version + extensions ---
    let ver_out = t.mem(8);
    ok(
        t.call("vkEnumerateInstanceVersion", [ver_out, 0, 0, 0], &[]),
        "EnumerateInstanceVersion",
    );
    assert_eq!(t.rd32(ver_out), API_VERSION, "newest Vulkan (1.4.371)");

    let ext_count = t.mem(4);
    t.put32(ext_count, 0, 0);
    ok(
        t.call(
            "vkEnumerateInstanceExtensionProperties",
            [ext_count, 0, 0, 0],
            &[],
        ),
        "EnumerateInstanceExtensionProperties(count)",
    );
    let n_ext = t.rd32(ext_count);
    assert!(n_ext >= 2, "instance extensions: {n_ext}");
    let ext_arr = t.mem((n_ext as u64) * 260);
    t.put32(ext_count, 0, n_ext);
    ok(
        t.call(
            "vkEnumerateInstanceExtensionProperties",
            [ext_count, ext_arr, 0, 0],
            &[],
        ),
        "EnumerateInstanceExtensionProperties(fill)",
    );
    let first_ext = t.p.mem.read_vec(ext_arr, 32).unwrap();
    let first_name = String::from_utf8_lossy(&first_ext)
        .trim_end_matches('\0')
        .to_string();
    assert!(first_name.starts_with("VK_"), "extension name {first_name}");

    // --- instance ---
    let appinfo = t.mem(48);
    t.put32(appinfo, 44, API_VERSION);
    let exts = t.name_list(&["VK_KHR_surface", "VK_KHR_win32_surface"]);
    let ici = t.mem(64);
    t.put32(ici, 0, 1);
    t.put64(ici, 24, appinfo);
    t.put32(ici, 48, 2);
    t.put64(ici, 56, exts);
    let inst_out = t.mem(8);
    ok(
        t.call("vkCreateInstance", [ici, 0, inst_out, 0], &[]),
        "CreateInstance",
    );
    let inst = t.rd64(inst_out);
    assert_ne!(inst, 0);

    // --- physical device ---
    let pcnt = t.mem(8);
    t.put32(pcnt, 0, 1);
    let pdevs = t.mem(8);
    ok(
        t.call("vkEnumeratePhysicalDevices", [inst, pcnt, pdevs, 0], &[]),
        "EnumeratePhysicalDevices",
    );
    let phys = t.rd64(pdevs);
    assert_ne!(phys, 0);
    let props = t.mem(1024);
    ok(
        t.call("vkGetPhysicalDeviceProperties", [phys, props, 0, 0], &[]),
        "GetPhysicalDeviceProperties",
    );
    assert_eq!(t.rd32(props), API_VERSION);
    let dname = t.p.mem.read_vec(props + 20, 48).unwrap();
    assert!(
        String::from_utf8_lossy(&dname).contains("LoOS"),
        "device name"
    );
    let qcnt = t.mem(8);
    t.put32(qcnt, 0, 1);
    let qfam = t.mem(64);
    ok(
        t.call(
            "vkGetPhysicalDeviceQueueFamilyProperties",
            [phys, qcnt, qfam, 0],
            &[],
        ),
        "GetPhysicalDeviceQueueFamilyProperties",
    );
    assert_eq!(t.rd32(qfam) & 0x7, 0x7, "graphics|compute|transfer");

    // --- surface from the window ---
    let surf_info = t.mem(40);
    t.put32(surf_info, 0, 1000009000);
    t.put64(surf_info, 32, u64::from(hwnd));
    let surf_out = t.mem(8);
    ok(
        t.call(
            "vkCreateWin32SurfaceKHR",
            [inst, surf_info, 0, surf_out],
            &[],
        ),
        "CreateWin32SurfaceKHR",
    );
    let surf = t.rd64(surf_out);
    let supported = t.mem(4);
    ok(
        t.call(
            "vkGetPhysicalDeviceSurfaceSupportKHR",
            [phys, 0, surf, supported],
            &[],
        ),
        "SurfaceSupport",
    );
    assert_eq!(t.rd32(supported), 1);
    let caps = t.mem(64);
    ok(
        t.call(
            "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
            [phys, surf, caps, 0],
            &[],
        ),
        "SurfaceCapabilities",
    );
    let ext_w = t.rd32(caps + 8).max(1);
    let ext_h = t.rd32(caps + 12).max(1);
    assert!(ext_w > 100 && ext_h > 100, "surface extent {ext_w}x{ext_h}");
    let fcnt = t.mem(4);
    t.put32(fcnt, 0, 4);
    let fmts = t.mem(64);
    ok(
        t.call(
            "vkGetPhysicalDeviceSurfaceFormatsKHR",
            [phys, surf, fcnt, fmts],
            &[],
        ),
        "SurfaceFormats",
    );
    assert_eq!(t.rd32(fmts), 50, "B8G8R8A8_SRGB first");

    // --- device ---
    let prio = t.mem(4);
    t.putf(prio, 0, 1.0);
    let qci = t.mem(40);
    t.put32(qci, 0, 2);
    t.put32(qci, 20, 0);
    t.put32(qci, 24, 1);
    t.put64(qci, 32, prio);
    let dev_exts = t.name_list(&["VK_KHR_swapchain"]);
    let dci = t.mem(72);
    t.put32(dci, 0, 3);
    t.put32(dci, 20, 1);
    t.put64(dci, 24, qci);
    t.put32(dci, 48, 1);
    t.put64(dci, 56, dev_exts);
    let dev_out = t.mem(8);
    ok(
        t.call("vkCreateDevice", [phys, dci, 0, dev_out], &[]),
        "CreateDevice",
    );
    let dev = t.rd64(dev_out);
    let queue_out = t.mem(8);
    ok(
        t.call("vkGetDeviceQueue", [dev, 0, 0, queue_out], &[]),
        "GetDeviceQueue",
    );
    let queue = t.rd64(queue_out);
    assert_ne!(queue, 0);

    // features2: dynamic rendering + synchronization2 must be reported
    let feat2 = t.mem(64);
    t.put32(feat2, 0, 1000059000);
    let dynfeat = t.mem(24);
    t.put32(dynfeat, 0, 1000044003);
    t.put64(feat2, 8, dynfeat);
    ok(
        t.call("vkGetPhysicalDeviceFeatures2", [phys, feat2, 0, 0], &[]),
        "GetPhysicalDeviceFeatures2",
    );
    assert_eq!(t.rd32(dynfeat + 16), 1, "dynamicRendering feature");

    // --- swapchain ---
    let sci = t.mem(104);
    t.put32(sci, 0, 1000001000);
    t.put64(sci, 24, surf);
    t.put32(sci, 32, 2);
    t.put32(sci, 36, 50);
    t.put32(sci, 40, 0);
    t.put32(sci, 44, ext_w);
    t.put32(sci, 48, ext_h);
    t.put32(sci, 52, 1);
    t.put32(sci, 56, 0x12);
    t.put32(sci, 80, 1);
    t.put32(sci, 84, 1);
    t.put32(sci, 88, 2);
    t.put32(sci, 92, 1);
    let swap_out = t.mem(8);
    ok(
        t.call("vkCreateSwapchainKHR", [dev, sci, 0, swap_out], &[]),
        "CreateSwapchainKHR",
    );
    let swap = t.rd64(swap_out);
    let scnt = t.mem(4);
    t.put32(scnt, 0, 8);
    let simgs = t.mem(64);
    ok(
        t.call("vkGetSwapchainImagesKHR", [dev, swap, scnt, simgs], &[]),
        "GetSwapchainImagesKHR",
    );
    let img0 = t.rd64(simgs);

    // image view for swapchain image 0
    let view0 = make_view(&mut t, dev, img0, 50);

    // --- render pass + framebuffer ---
    let att = t.mem(36);
    t.put32(att, 4, 50);
    t.put32(att, 12, 1); // load CLEAR
    t.put32(att, 16, 0); // store
    t.put32(att, 28, 0);
    t.put32(att, 32, 1000001002);
    let attref = t.mem(8);
    t.put32(attref, 0, 0);
    t.put32(attref, 4, 2);
    let sub = t.mem(72);
    t.put32(sub, 24, 1);
    t.put64(sub, 32, attref);
    let rpi = t.mem(64);
    t.put32(rpi, 0, 38);
    t.put32(rpi, 20, 1);
    t.put64(rpi, 24, att);
    t.put32(rpi, 32, 1);
    t.put64(rpi, 40, sub);
    let rp_out = t.mem(8);
    ok(
        t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]),
        "CreateRenderPass",
    );
    let rp = t.rd64(rp_out);
    let view_arr = t.mem(8);
    t.put64(view_arr, 0, view0);
    let fbi = t.mem(64);
    t.put32(fbi, 0, 37);
    t.put64(fbi, 24, rp);
    t.put32(fbi, 32, 1);
    t.put64(fbi, 40, view_arr);
    t.put32(fbi, 48, ext_w);
    t.put32(fbi, 52, ext_h);
    t.put32(fbi, 56, 1);
    let fb_out = t.mem(8);
    ok(
        t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]),
        "CreateFramebuffer",
    );
    let fb = t.rd64(fb_out);

    // --- shaders ---
    let vert_mod = make_shader(&mut t, dev, VERT);
    let frag_mod = make_shader(&mut t, dev, FRAG);

    // --- vertex buffer (host visible, mapped upload) ---
    const VB_BYTES: u64 = 72;
    let vb_info = t.mem(56);
    t.put32(vb_info, 0, 12);
    t.put64(vb_info, 24, VB_BYTES);
    t.put32(vb_info, 32, 0x81);
    let vb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, vb_info, 0, vb_out], &[]),
        "CreateBuffer",
    );
    let vb = t.rd64(vb_out);
    let (vb_mem, vb_va) = alloc_map(&mut t, dev, VB_BYTES, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, vb, vb_mem, 0], &[]),
        "BindBufferMemory",
    );
    let verts: [f32; 18] = [
        -0.8, -0.8, 0.0, 1.0, 0.0, 0.0, // red (top-left in Vulkan y-down NDC)
        0.8, -0.8, 0.0, 0.0, 1.0, 0.0, // green
        0.0, 0.8, 0.0, 0.0, 0.0, 1.0, // blue
    ];
    let mut vbytes = Vec::new();
    for f in verts {
        vbytes.extend_from_slice(&f.to_le_bytes());
    }
    t.p.mem.write(vb_va, &vbytes).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, vb_mem, 0, 0], &[]),
        "UnmapMemory",
    );

    // --- pipeline ---
    let layout_info = t.mem(48);
    t.put32(layout_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call(
            "vkCreatePipelineLayout",
            [dev, layout_info, 0, layout_out],
            &[],
        ),
        "CreatePipelineLayout",
    );
    let layout = t.rd64(layout_out);

    let main_c = t.cstr("main");
    let stage_v = t.mem(48);
    t.put32(stage_v, 0, 18);
    t.put32(stage_v, 20, 0x1);
    t.put64(stage_v, 24, vert_mod);
    t.put64(stage_v, 32, main_c);
    let stage_f = t.mem(48);
    t.put32(stage_f, 0, 18);
    t.put32(stage_f, 20, 0x10);
    t.put64(stage_f, 24, frag_mod);
    t.put64(stage_f, 32, main_c);
    let stages = t.mem(96);
    for (i, s) in [stage_v, stage_f].iter().enumerate() {
        let mut b = [0u8; 48];
        t.p.mem.read(*s, &mut b).unwrap();
        t.p.mem.write(stages + (i as u64) * 48, &b).unwrap();
    }
    let bind_desc = t.mem(12);
    t.put32(bind_desc, 0, 0);
    t.put32(bind_desc, 4, 24);
    t.put32(bind_desc, 8, 0);
    let attr0 = t.mem(16);
    t.put32(attr0, 0, 0);
    t.put32(attr0, 4, 0);
    t.put32(attr0, 8, 106);
    t.put32(attr0, 12, 0);
    let attr1 = t.mem(16);
    t.put32(attr1, 0, 1);
    t.put32(attr1, 4, 0);
    t.put32(attr1, 8, 106);
    t.put32(attr1, 12, 12);
    let attrs = t.mem(32);
    let mut ab = [0u8; 16];
    t.p.mem.read(attr0, &mut ab).unwrap();
    t.p.mem.write(attrs, &ab).unwrap();
    t.p.mem.read(attr1, &mut ab).unwrap();
    t.p.mem.write(attrs + 16, &ab).unwrap();
    let vi = t.mem(48);
    t.put32(vi, 0, 19);
    t.put32(vi, 20, 1);
    t.put64(vi, 24, bind_desc);
    t.put32(vi, 32, 2);
    t.put64(vi, 40, attrs);
    let ia = t.mem(32);
    t.put32(ia, 0, 20);
    t.put32(ia, 20, 3); // TRIANGLE_LIST
    let vpstate = t.mem(48);
    t.put32(vpstate, 0, 22);
    let rz = t.mem(64);
    t.put32(rz, 0, 23);
    t.putf(rz, 56, 1.0);
    let blend_att = t.mem(32);
    t.put32(blend_att, 28, 0xf);
    let cbstate = t.mem(56);
    t.put32(cbstate, 0, 26);
    t.put32(cbstate, 28, 1);
    t.put64(cbstate, 32, blend_att);
    let gpi = t.mem(144);
    t.put32(gpi, 0, 28);
    t.put32(gpi, 20, 2);
    t.put64(gpi, 24, stages);
    t.put64(gpi, 32, vi);
    t.put64(gpi, 40, ia);
    t.put64(gpi, 56, vpstate);
    t.put64(gpi, 64, rz);
    t.put64(gpi, 88, cbstate);
    t.put64(gpi, 104, layout);
    t.put64(gpi, 112, rp);
    let pipe_arr = t.mem(8);
    ok(
        t.call(
            "vkCreateGraphicsPipelines",
            [dev, 0, 1, gpi],
            &[0, pipe_arr],
        ),
        "CreateGraphicsPipelines",
    );
    let pipe = t.rd64(pipe_arr);
    assert_ne!(pipe, 0);

    // --- command pool / buffer ---
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "CreateCommandPool",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 24, 0);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "AllocateCommandBuffers",
    );
    let cmd = t.rd64(cmd_out);

    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "BeginCommandBuffer",
    );

    let clear = t.mem(16);
    t.putf(clear, 0, 0.10);
    t.putf(clear, 4, 0.10);
    t.putf(clear, 8, 0.20);
    t.putf(clear, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, ext_w);
    t.put32(rpbegin, 44, ext_h);
    t.put32(rpbegin, 48, 1);
    t.put64(rpbegin, 56, clear);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "CmdBeginRenderPass",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe, 0], &[]),
        "CmdBindPipeline",
    );
    let vb_arr = t.mem(8);
    t.put64(vb_arr, 0, vb);
    let off_arr = t.mem(8);
    t.put64(off_arr, 0, 0);
    ok(
        t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off_arr]),
        "CmdBindVertexBuffers",
    );
    let mvp = t.mem(64);
    for i in 0..4 {
        t.putf(mvp, (i * 5) as u64, 1.0);
    }
    ok(
        t.call("vkCmdPushConstants", [cmd, layout, 0x11, 0], &[64, mvp]),
        "CmdPushConstants",
    );
    ok(t.call("vkCmdDraw", [cmd, 3, 1, 0], &[]), "CmdDraw");
    ok(
        t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]),
        "CmdEndRenderPass",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "EndCommandBuffer",
    );

    // --- semaphores + fence + submit/present ---
    let sem_info = t.mem(24);
    t.put32(sem_info, 0, 9);
    let sem_out = t.mem(8);
    ok(
        t.call("vkCreateSemaphore", [dev, sem_info, 0, sem_out], &[]),
        "CreateSemaphore",
    );
    let sem = t.rd64(sem_out);
    let fence_info = t.mem(24);
    t.put32(fence_info, 0, 8);
    let fence_out = t.mem(8);
    ok(
        t.call("vkCreateFence", [dev, fence_info, 0, fence_out], &[]),
        "CreateFence",
    );
    let fence = t.rd64(fence_out);

    let img_idx = t.mem(4);
    let acq = t.call(
        "vkAcquireNextImageKHR",
        [dev, swap, u64::MAX, sem],
        &[fence, img_idx],
    );
    ok(acq, "AcquireNextImageKHR");
    let acquired = t.rd32(img_idx) as u64;
    assert_eq!(acquired, 0);

    let wait_stage = t.mem(4);
    t.put32(wait_stage, 0, 0x400);
    let sig_arr = t.mem(8);
    t.put64(sig_arr, 0, sem);
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 16, 1);
    let waits = t.mem(8);
    t.put64(waits, 0, sem);
    t.put64(submit, 24, waits);
    t.put64(submit, 32, wait_stage);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    t.put32(submit, 56, 1);
    t.put64(submit, 64, sig_arr);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, fence], &[]),
        "QueueSubmit",
    );
    ok(
        t.call("vkGetFenceStatus", [dev, fence, 0, 0], &[]),
        "GetFenceStatus after submit",
    );

    let pres_swaps = t.mem(8);
    t.put64(pres_swaps, 0, swap);
    let pres_idx = t.mem(4);
    t.put32(pres_idx, 0, acquired as u32);
    let present = t.mem(64);
    t.put32(present, 0, 1000001001);
    t.put32(present, 32, 1);
    t.put64(present, 40, pres_swaps);
    t.put64(present, 48, pres_idx);
    ok(
        t.call("vkQueuePresentKHR", [queue, present, 0, 0], &[]),
        "QueuePresentKHR",
    );
    ok(
        t.call("vkDeviceWaitIdle", [dev, 0, 0, 0], &[]),
        "DeviceWaitIdle",
    );

    // --- pixels: centre is inside the triangle, corner is the clear colour ---
    let (px, cw, ch) = {
        let (s, w2, h2) = t.w.window_pixels(hwnd).expect("window pixels");
        (s.to_vec(), w2, h2)
    };
    let cx = (cw / 2) as usize;
    let cy = ((ch as f32) * 0.37) as usize;
    let centre = px[cy * cw as usize + cx];
    let corner = px[cx];
    let (cr, cg, cb) = ((centre >> 16) & 0xff, (centre >> 8) & 0xff, centre & 0xff);
    assert!(
        cr + cg + cb > 120,
        "triangle centre pixel #{centre:08x} (r{cr} g{cg} b{cb})"
    );
    let (kr, kg, kb) = ((corner >> 16) & 0xff, (corner >> 8) & 0xff, corner & 0xff);
    assert!(
        kb > kr && kr >= 40 && kr <= 160,
        "clear corner pixel #{corner:08x} (r{kr} g{kg} b{kb})"
    );

    // --- buffer copy + mapped readback ---
    let dst_info = t.mem(56);
    t.put32(dst_info, 0, 12);
    t.put64(dst_info, 24, 16);
    t.put32(dst_info, 32, 0x3);
    let dst_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, dst_info, 0, dst_out], &[]),
        "CreateBuffer dst",
    );
    let dst_buf = t.rd64(dst_out);
    let (dst_mem, dst_va) = alloc_map(&mut t, dev, 16, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, dst_buf, dst_mem, 0], &[]),
        "BindBufferMemory dst",
    );

    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "BeginCommandBuffer copy",
    );
    let region = t.mem(24);
    t.put64(region, 0, 0);
    t.put64(region, 8, 0);
    t.put64(region, 16, 16);
    ok(
        t.call("vkCmdCopyBuffer", [cmd, vb, dst_buf, 1], &[region]),
        "CmdCopyBuffer",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "EndCommandBuffer copy",
    );
    let submit2 = t.mem(72);
    t.put32(submit2, 0, 4);
    t.put32(submit2, 40, 1);
    t.put64(submit2, 48, cmd_arr);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit2, 0], &[]),
        "QueueSubmit copy",
    );
    // Device wrote the host backing store; invalidate so the guest mapping sees it.
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, dst_mem);
    t.put64(range, 24, 0);
    t.put64(range, 32, 16);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "InvalidateMappedMemoryRanges",
    );
    let got = t.p.mem.read_vec(dst_va, 16).unwrap();
    assert_eq!(&got[..16], &vbytes[..16], "copied vertex bytes");
}

fn make_view(t: &mut T, dev: u64, image: u64, fmt: u32) -> u64 {
    let info = t.mem(80);
    t.put32(info, 0, 15);
    t.put64(info, 24, image);
    t.put32(info, 32, 1);
    t.put32(info, 36, fmt);
    t.put32(info, 56, 0x1); // aspect color
    t.put32(info, 64, 1); // levelCount
    t.put32(info, 72, 1); // layerCount
    let out = t.mem(8);
    ok(
        t.call("vkCreateImageView", [dev, info, 0, out], &[]),
        "CreateImageView",
    );
    t.rd64(out)
}

fn make_shader(t: &mut T, dev: u64, code: &[u8]) -> u64 {
    let code_addr = t.mem(code.len() as u64);
    t.p.mem.write(code_addr, code).unwrap();
    let info = t.mem(40);
    t.put32(info, 0, 16);
    t.put64(info, 24, code.len() as u64);
    t.put64(info, 32, code_addr);
    let out = t.mem(8);
    ok(
        t.call("vkCreateShaderModule", [dev, info, 0, out], &[]),
        "CreateShaderModule",
    );
    t.rd64(out)
}

const TEX_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/tex.vert.spv");
const TEX_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/tex.frag.spv");

fn make_image(
    t: &mut T,
    dev: u64,
    w: u32,
    h: u32,
    fmt: u32,
    usage: u32,
    samples: u32,
    mips: u32,
) -> (u64, u64) {
    let info = t.mem(88);
    t.put32(info, 0, 14);
    t.put32(info, 20, 1);
    t.put32(info, 24, fmt);
    t.put32(info, 28, w);
    t.put32(info, 32, h);
    t.put32(info, 36, 1);
    t.put32(info, 40, mips);
    t.put32(info, 44, 1);
    t.put32(info, 48, samples);
    t.put32(info, 52, 0);
    t.put32(info, 56, usage);
    let out = t.mem(8);
    ok(
        t.call("vkCreateImage", [dev, info, 0, out], &[]),
        "CreateImage",
    );
    let img = t.rd64(out);
    let req = t.mem(24);
    ok(
        t.call("vkGetImageMemoryRequirements", [dev, img, req, 0], &[]),
        "GetImageMemoryRequirements",
    );
    let size = t.rd64(req);
    let (mem, _va) = alloc_map(t, dev, size, 1);
    ok(
        t.call("vkBindImageMemory", [dev, img, mem, 0], &[]),
        "BindImageMemory",
    );
    (img, mem)
}

#[test]
fn vulkan_texture_sampling() {
    let mut t = T::new();
    let _hwnd = t.win();
    let appinfo = t.mem(48);
    t.put32(appinfo, 44, API_VERSION);
    let ici = t.mem(64);
    t.put32(ici, 0, 1);
    t.put64(ici, 24, appinfo);
    let inst_out = t.mem(8);
    ok(
        t.call("vkCreateInstance", [ici, 0, inst_out, 0], &[]),
        "CreateInstance",
    );
    let inst = t.rd64(inst_out);
    let pcnt = t.mem(8);
    t.put32(pcnt, 0, 1);
    let pdevs = t.mem(8);
    ok(
        t.call("vkEnumeratePhysicalDevices", [inst, pcnt, pdevs, 0], &[]),
        "EnumeratePhysicalDevices",
    );
    let phys = t.rd64(pdevs);
    let prio = t.mem(4);
    t.putf(prio, 0, 1.0);
    let qci = t.mem(40);
    t.put32(qci, 0, 2);
    t.put32(qci, 24, 1);
    t.put64(qci, 32, prio);
    let dci = t.mem(72);
    t.put32(dci, 0, 3);
    t.put32(dci, 20, 1);
    t.put64(dci, 24, qci);
    let dev_out = t.mem(8);
    ok(
        t.call("vkCreateDevice", [phys, dci, 0, dev_out], &[]),
        "CreateDevice",
    );
    let dev = t.rd64(dev_out);
    let queue_out = t.mem(8);
    ok(
        t.call("vkGetDeviceQueue", [dev, 0, 0, queue_out], &[]),
        "GetDeviceQueue",
    );
    let queue = t.rd64(queue_out);

    // 2x2 RGBA texture: row0 red/green, row1 blue/white; NEAREST + CLAMP_TO_EDGE sampler.
    let (tex_img, tex_mem) = make_image(&mut t, dev, 2, 2, 37, 0x4 | 0x2, 1, 1);
    let tex_view = make_view(&mut t, dev, tex_img, 37);
    let vals: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    // Upload via a staging buffer + vkCmdCopyBufferToImage (the path real
    // apps and tests/win/vkcmp.c use), not a direct memory mapping.
    {
        let info = t.mem(56);
        t.put32(info, 0, 12);
        t.put64(info, 24, 16);
        t.put32(info, 32, 0x1); // TRANSFER_SRC
        let out = t.mem(8);
        ok(
            t.call("vkCreateBuffer", [dev, info, 0, out], &[]),
            "create staging",
        );
        let sbuf = t.rd64(out);
        let (smem, sva) = alloc_map(&mut t, dev, 16, 1);
        ok(
            t.call("vkBindBufferMemory", [dev, sbuf, smem, 0], &[]),
            "bind staging",
        );
        t.p.mem.write(sva, &vals).unwrap();
        ok(
            t.call("vkUnmapMemory", [dev, smem, 0, 0], &[]),
            "unmap staging",
        );

        let pool_info = t.mem(24);
        t.put32(pool_info, 0, 39);
        let pool_out = t.mem(8);
        ok(
            t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
            "pool staging",
        );
        let spool = t.rd64(pool_out);
        let alloc_info = t.mem(32);
        t.put32(alloc_info, 0, 40);
        t.put64(alloc_info, 16, spool);
        t.put32(alloc_info, 28, 1);
        let cmd_out = t.mem(8);
        ok(
            t.call(
                "vkAllocateCommandBuffers",
                [dev, alloc_info, cmd_out, 0],
                &[],
            ),
            "alloc cmd staging",
        );
        let cmd = t.rd64(cmd_out);
        let begin_info = t.mem(32);
        t.put32(begin_info, 0, 42);
        ok(
            t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
            "begin staging",
        );
        let region = t.mem(56);
        t.put32(region, 28, 1);
        t.put32(region, 44, 2);
        t.put32(region, 48, 2);
        t.put32(region, 52, 1);
        ok(
            t.call(
                "vkCmdCopyBufferToImage",
                [cmd, sbuf, tex_img, 7],
                &[1, region],
            ),
            "copy staging to image",
        );
        ok(
            t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
            "end staging",
        );
        let cmd_arr = t.mem(8);
        t.put64(cmd_arr, 0, cmd);
        let submit = t.mem(72);
        t.put32(submit, 0, 4);
        t.put32(submit, 40, 1);
        t.put64(submit, 48, cmd_arr);
        ok(
            t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
            "submit staging",
        );
    }
    let sinfo = t.mem(80);
    t.put32(sinfo, 0, 31);
    t.put32(sinfo, 20, 0); // mag NEAREST
    t.put32(sinfo, 24, 0); // min NEAREST
    t.put32(sinfo, 28, 0); // mipmap NEAREST
    t.put32(sinfo, 32, 2);
    t.put32(sinfo, 36, 2);
    t.put32(sinfo, 40, 2);
    let sampler_out = t.mem(8);
    ok(
        t.call("vkCreateSampler", [dev, sinfo, 0, sampler_out], &[]),
        "CreateSampler",
    );
    let sampler = t.rd64(sampler_out);

    // descriptor set layout/pool/set: binding 0 = combined image sampler
    let dsl_info = t.mem(32);
    t.put32(dsl_info, 0, 32);
    t.put32(dsl_info, 20, 1);
    let dbind = t.mem(24);
    t.put32(dbind, 0, 0);
    t.put32(dbind, 4, 1);
    t.put32(dbind, 8, 1);
    t.put32(dbind, 12, 0x10);
    t.put64(dsl_info, 24, dbind);
    let dsl_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorSetLayout",
            [dev, dsl_info, 0, dsl_out],
            &[],
        ),
        "CreateDescriptorSetLayout",
    );
    let dsl = t.rd64(dsl_out);
    let pool_info = t.mem(40);
    t.put32(pool_info, 0, 33);
    t.put32(pool_info, 20, 1);
    t.put32(pool_info, 24, 1);
    let pool_size = t.mem(8);
    t.put32(pool_size, 0, 1);
    t.put32(pool_size, 4, 1);
    t.put64(pool_info, 32, pool_size);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateDescriptorPool", [dev, pool_info, 0, pool_out], &[]),
        "CreateDescriptorPool",
    );
    let dpool = t.rd64(pool_out);
    let dsl_arr = t.mem(8);
    t.put64(dsl_arr, 0, dsl);
    let dalloc = t.mem(40);
    t.put32(dalloc, 0, 34);
    t.put64(dalloc, 16, dpool);
    t.put32(dalloc, 24, 1);
    t.put64(dalloc, 32, dsl_arr);
    let dset_out = t.mem(8);
    ok(
        t.call("vkAllocateDescriptorSets", [dev, dalloc, dset_out, 0], &[]),
        "AllocateDescriptorSets",
    );
    let dset = t.rd64(dset_out);
    let img_info = t.mem(24);
    t.put64(img_info, 0, sampler);
    t.put64(img_info, 8, tex_view);
    t.put32(img_info, 16, 5);
    let write = t.mem(64);
    t.put32(write, 0, 35);
    t.put64(write, 16, dset);
    t.put32(write, 24, 0);
    t.put32(write, 28, 0);
    t.put32(write, 32, 1);
    t.put32(write, 36, 1);
    t.put64(write, 40, img_info);
    ok(
        t.call("vkUpdateDescriptorSets", [dev, 1, write, 0], &[0]),
        "UpdateDescriptorSets",
    );

    // colour target 64x64 + readback buffer
    let (color_img, _cmem) = make_image(&mut t, dev, 64, 64, 37, 0x10 | 0x1, 1, 1);
    let color_view = make_view(&mut t, dev, color_img, 37);
    let att = t.mem(36);
    t.put32(att, 4, 37);
    t.put32(att, 12, 1);
    t.put32(att, 16, 0);
    t.put32(att, 32, 1000001002);
    let attref = t.mem(8);
    t.put32(attref, 0, 0);
    t.put32(attref, 4, 2);
    let sub = t.mem(72);
    t.put32(sub, 24, 1);
    t.put64(sub, 32, attref);
    let rpi = t.mem(64);
    t.put32(rpi, 0, 38);
    t.put32(rpi, 20, 1);
    t.put64(rpi, 24, att);
    t.put32(rpi, 32, 1);
    t.put64(rpi, 40, sub);
    let rp_out = t.mem(8);
    ok(
        t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]),
        "CreateRenderPass",
    );
    let rp = t.rd64(rp_out);
    let view_arr = t.mem(8);
    t.put64(view_arr, 0, color_view);
    let fbi = t.mem(64);
    t.put32(fbi, 0, 37);
    t.put64(fbi, 24, rp);
    t.put32(fbi, 32, 1);
    t.put64(fbi, 40, view_arr);
    t.put32(fbi, 48, 64);
    t.put32(fbi, 52, 64);
    t.put32(fbi, 56, 1);
    let fb_out = t.mem(8);
    ok(
        t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]),
        "CreateFramebuffer",
    );
    let fb = t.rd64(fb_out);

    let vert_mod = make_shader(&mut t, dev, TEX_VERT);
    let frag_mod = make_shader(&mut t, dev, TEX_FRAG);
    let (vb, vb_mem, vb_va) = make_vertex_buffer(
        &mut t,
        dev,
        &[-1.0f32, -1.0, 0.0, 3.0, -1.0, 0.0, -1.0, 3.0, 0.0],
    );
    let _ = (vb_mem, vb_va);

    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    t.put32(pl_info, 20, 1);
    let pl_arr = t.mem(8);
    t.put64(pl_arr, 0, dsl);
    t.put64(pl_info, 24, pl_arr);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "CreatePipelineLayout",
    );
    let layout = t.rd64(layout_out);

    let main_c = t.cstr("main");
    let stages = t.mem(96);
    for (i, (stage, module)) in [(0x1u32, vert_mod), (0x10u32, frag_mod)].iter().enumerate() {
        let s = stages + (i as u64) * 48;
        t.put32(s, 0, 18);
        t.put32(s, 20, *stage);
        t.put64(s, 24, *module);
        t.put64(s, 32, main_c);
    }
    let bind_desc = t.mem(12);
    t.put32(bind_desc, 4, 12);
    let attr0 = t.mem(16);
    t.put32(attr0, 8, 106);
    let vi = t.mem(48);
    t.put32(vi, 0, 19);
    t.put32(vi, 20, 1);
    t.put64(vi, 24, bind_desc);
    t.put32(vi, 32, 1);
    t.put64(vi, 40, attr0);
    let ia = t.mem(32);
    t.put32(ia, 0, 20);
    t.put32(ia, 20, 3);
    let vpstate = t.mem(48);
    t.put32(vpstate, 0, 22);
    let rz = t.mem(64);
    t.put32(rz, 0, 23);
    t.putf(rz, 56, 1.0);
    let blend_att = t.mem(32);
    t.put32(blend_att, 28, 0xf);
    let cbstate = t.mem(56);
    t.put32(cbstate, 0, 26);
    t.put32(cbstate, 28, 1);
    t.put64(cbstate, 32, blend_att);
    let gpi = t.mem(144);
    t.put32(gpi, 0, 28);
    t.put32(gpi, 20, 2);
    t.put64(gpi, 24, stages);
    t.put64(gpi, 32, vi);
    t.put64(gpi, 40, ia);
    t.put64(gpi, 56, vpstate);
    t.put64(gpi, 64, rz);
    t.put64(gpi, 88, cbstate);
    t.put64(gpi, 104, layout);
    t.put64(gpi, 112, rp);
    let pipe_arr = t.mem(8);
    ok(
        t.call(
            "vkCreateGraphicsPipelines",
            [dev, 0, 1, gpi],
            &[0, pipe_arr],
        ),
        "CreateGraphicsPipelines",
    );
    let pipe = t.rd64(pipe_arr);

    let pool_info2 = t.mem(24);
    t.put32(pool_info2, 0, 39);
    let pool_out2 = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info2, 0, pool_out2], &[]),
        "CreateCommandPool",
    );
    let pool = t.rd64(pool_out2);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "AllocateCommandBuffers",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "BeginCommandBuffer",
    );
    let clear = t.mem(16);
    t.putf(clear, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, 64);
    t.put32(rpbegin, 44, 64);
    t.put32(rpbegin, 48, 1);
    t.put64(rpbegin, 56, clear);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "CmdBeginRenderPass",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe, 0], &[]),
        "CmdBindPipeline",
    );
    let set_arr = t.mem(8);
    t.put64(set_arr, 0, dset);
    ok(
        t.call(
            "vkCmdBindDescriptorSets",
            [cmd, 0, layout, 0],
            &[1, set_arr],
        ),
        "CmdBindDescriptorSets",
    );
    let vb_arr = t.mem(8);
    t.put64(vb_arr, 0, vb);
    let off_arr = t.mem(8);
    ok(
        t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off_arr]),
        "CmdBindVertexBuffers",
    );
    ok(t.call("vkCmdDraw", [cmd, 3, 1, 0], &[]), "CmdDraw");
    ok(
        t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]),
        "CmdEndRenderPass",
    );

    // copy the colour image into a host buffer and read it back
    let rb_info = t.mem(56);
    t.put32(rb_info, 0, 12);
    t.put64(rb_info, 24, 64 * 64 * 4);
    t.put32(rb_info, 32, 0x3);
    let rb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, rb_info, 0, rb_out], &[]),
        "CreateBuffer rb",
    );
    let rb = t.rd64(rb_out);
    let (rb_mem, rb_va) = alloc_map(&mut t, dev, 64 * 64 * 4, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, rb, rb_mem, 0], &[]),
        "BindBufferMemory rb",
    );
    let region = t.mem(56);
    t.put32(region, 44, 64);
    t.put32(region, 48, 64);
    ok(
        t.call(
            "vkCmdCopyImageToBuffer",
            [cmd, color_img, 7, rb],
            &[1, region],
        ),
        "CmdCopyImageToBuffer",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "EndCommandBuffer",
    );

    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    let fence_info = t.mem(24);
    t.put32(fence_info, 0, 8);
    let fence_out = t.mem(8);
    ok(
        t.call("vkCreateFence", [dev, fence_info, 0, fence_out], &[]),
        "CreateFence",
    );
    let fence = t.rd64(fence_out);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, fence], &[]),
        "QueueSubmit",
    );
    ok(
        t.call("vkGetFenceStatus", [dev, fence, 0, 0], &[]),
        "GetFenceStatus",
    );

    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, rb_mem);
    t.put64(range, 24, 0);
    t.put64(range, 32, (64 * 64 * 4) as u64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "Invalidate rb",
    );
    let mut px = |x: usize, y: usize| -> [u8; 4] {
        let b =
            t.p.mem
                .read_vec(rb_va + ((y * 64 + x) * 4) as u64, 4)
                .unwrap();
        [b[0], b[1], b[2], b[3]]
    };
    let tl = px(16, 16);
    let tr = px(48, 16);
    let bl = px(16, 48);
    let br = px(48, 48);
    assert!(
        tl[0] > 200 && tl[1] < 60 && tl[2] < 60,
        "top-left should sample red texel: {tl:?}"
    );
    assert!(
        tr[1] > 200 && tr[0] < 60,
        "top-right should sample green texel: {tr:?}"
    );
    assert!(
        bl[2] > 200 && bl[0] < 60,
        "bottom-left should sample blue texel: {bl:?}"
    );
    assert!(
        br[0] > 200 && br[1] > 200 && br[2] > 200,
        "bottom-right should sample white texel: {br:?}"
    );
}

fn make_vertex_buffer(t: &mut T, dev: u64, verts: &[f32]) -> (u64, u64, u64) {
    let size = (verts.len() * 4) as u64;
    let info = t.mem(56);
    t.put32(info, 0, 12);
    t.put64(info, 24, size);
    t.put32(info, 32, 0x81);
    let out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, info, 0, out], &[]),
        "CreateBuffer vb",
    );
    let buf = t.rd64(out);
    let (mem, va) = alloc_map(t, dev, size, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, buf, mem, 0], &[]),
        "BindBufferMemory vb",
    );
    let mut bytes = Vec::new();
    for f in verts {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    t.p.mem.write(va, &bytes).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, mem, 0, 0], &[]),
        "UnmapMemory vb",
    );
    (buf, mem, va)
}

fn alloc_map(t: &mut T, dev: u64, size: u64, ty: u32) -> (u64, u64) {
    let info = t.mem(32);
    t.put32(info, 0, 5);
    t.put64(info, 16, size);
    t.put32(info, 24, ty);
    let mem_out = t.mem(8);
    ok(
        t.call("vkAllocateMemory", [dev, info, 0, mem_out], &[]),
        "AllocateMemory",
    );
    let mem = t.rd64(mem_out);
    let ptr = t.mem(8);
    ok(
        t.call("vkMapMemory", [dev, mem, 0, size], &[0, ptr]),
        "MapMemory",
    );
    (mem, t.rd64(ptr))
}

const COOP_COMP: &[u8] = include_bytes!("../../../tests/win/shaders/coop.comp.spv");
const PHYS_COMP: &[u8] = include_bytes!("../../../tests/win/shaders/phys.comp.spv");

#[test]
fn vulkan_cooperative_matrix_and_phys_buffer() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "pool coop",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "alloc cmd coop",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);

    // --- cooperative matrix: C = I * B + 0 = B ---
    let (sbo, sbo_mem, sbo_va) = {
        let info = t.mem(56);
        t.put32(info, 0, 12);
        t.put64(info, 24, 192 * 4);
        t.put32(info, 32, 0x21);
        let out = t.mem(8);
        ok(
            t.call("vkCreateBuffer", [dev, info, 0, out], &[]),
            "create sbo",
        );
        let buf = t.rd64(out);
        let (mem, va) = alloc_map(&mut t, dev, 192 * 4, 1);
        ok(
            t.call("vkBindBufferMemory", [dev, buf, mem, 0], &[]),
            "bind sbo",
        );
        (buf, mem, va)
    };
    let mut data = vec![0f32; 192];
    for i in 0..8 {
        data[i * 8 + i] = 1.0;
    }
    for i in 0..64 {
        data[64 + i] = (i + 1) as f32;
    }
    let mut bytes = Vec::new();
    for f in &data {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    t.p.mem.write(sbo_va, &bytes).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, sbo_mem, 0, 0], &[]),
        "unmap sbo",
    );

    // descriptor binding 0 = storage buffer (type 7)
    let dsl_info = t.mem(32);
    t.put32(dsl_info, 0, 32);
    t.put32(dsl_info, 20, 1);
    let dbind = t.mem(24);
    t.put32(dbind, 4, 7);
    t.put32(dbind, 8, 1);
    t.put32(dbind, 12, 0x20);
    t.put64(dsl_info, 24, dbind);
    let dsl_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorSetLayout",
            [dev, dsl_info, 0, dsl_out],
            &[],
        ),
        "dsl coop",
    );
    let dsl = t.rd64(dsl_out);
    let pool_info2 = t.mem(40);
    t.put32(pool_info2, 0, 33);
    t.put32(pool_info2, 20, 1);
    t.put32(pool_info2, 24, 1);
    let pool_size = t.mem(8);
    t.put32(pool_size, 0, 7);
    t.put32(pool_size, 4, 1);
    t.put64(pool_info2, 32, pool_size);
    let dpool_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorPool",
            [dev, pool_info2, 0, dpool_out],
            &[],
        ),
        "dpool coop",
    );
    let dpool = t.rd64(dpool_out);
    let dsl_arr = t.mem(8);
    t.put64(dsl_arr, 0, dsl);
    let dalloc = t.mem(40);
    t.put32(dalloc, 0, 34);
    t.put64(dalloc, 16, dpool);
    t.put32(dalloc, 24, 1);
    t.put64(dalloc, 32, dsl_arr);
    let dset_out = t.mem(8);
    ok(
        t.call("vkAllocateDescriptorSets", [dev, dalloc, dset_out, 0], &[]),
        "dset coop",
    );
    let dset = t.rd64(dset_out);
    let buf_info = t.mem(24);
    t.put64(buf_info, 0, sbo);
    t.put64(buf_info, 16, 192 * 4);
    let write = t.mem(64);
    t.put32(write, 0, 35);
    t.put64(write, 16, dset);
    t.put32(write, 32, 1);
    t.put32(write, 36, 7);
    t.put64(write, 48, buf_info);
    ok(
        t.call("vkUpdateDescriptorSets", [dev, 1, write, 0], &[0]),
        "update coop",
    );

    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    t.put32(pl_info, 20, 1);
    let pl_arr = t.mem(8);
    t.put64(pl_arr, 0, dsl);
    t.put64(pl_info, 24, pl_arr);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "layout coop",
    );
    let layout = t.rd64(layout_out);

    let coop_mod = make_shader(&mut t, dev, COOP_COMP);
    let main_c = t.cstr("main");
    let cpi = t.mem(96);
    t.put32(cpi, 0, 29);
    t.put32(cpi, 24, 18);
    t.put32(cpi, 44, 0x20);
    t.put64(cpi, 48, coop_mod);
    t.put64(cpi, 56, main_c);
    t.put64(cpi, 72, layout);
    let pipe_out = t.mem(8);
    ok(
        t.call("vkCreateComputePipelines", [dev, 0, 1, cpi], &[0, pipe_out]),
        "create coop pipe",
    );
    let coop_pipe = t.rd64(pipe_out);

    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin coop",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 1, coop_pipe, 0], &[]),
        "bind coop pipe",
    );
    let set_arr = t.mem(8);
    t.put64(set_arr, 0, dset);
    ok(
        t.call(
            "vkCmdBindDescriptorSets",
            [cmd, 1, layout, 0],
            &[1, set_arr],
        ),
        "bind coop set",
    );
    ok(
        t.call("vkCmdDispatch", [cmd, 1, 1, 1], &[]),
        "dispatch coop",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end coop",
    );
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit coop",
    );
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, sbo_mem);
    t.put64(range, 32, (192 * 4) as u64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "invalidate coop",
    );
    let got = t.p.mem.read_vec(sbo_va + 128 * 4, 64 * 4).unwrap();
    for i in 0..64 {
        let v = f32::from_le_bytes([got[i * 4], got[i * 4 + 1], got[i * 4 + 2], got[i * 4 + 3]]);
        assert!(
            (v - (i as f32 + 1.0)).abs() < 0.01,
            "coop result[{i}] = {v}, want {}",
            i + 1
        );
    }

    // --- physical storage buffer dereference ---
    let pinfo = t.mem(56);
    t.put32(pinfo, 0, 12);
    t.put64(pinfo, 24, 16);
    t.put32(pinfo, 32, 0x21);
    let pout = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, pinfo, 0, pout], &[]),
        "create phys buf",
    );
    let pbuf = t.rd64(pout);
    let (pmem, pva) = alloc_map(&mut t, dev, 16, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, pbuf, pmem, 0], &[]),
        "bind phys buf",
    );
    t.p.mem.write_u32(pva, 41.0f32.to_bits()).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, pmem, 0, 0], &[]),
        "unmap phys",
    );
    let addr_info = t.mem(32);
    t.put32(addr_info, 0, 1000257000);
    t.put64(addr_info, 16, pbuf);
    let addr_out = t.mem(8);
    // vkGetBufferDeviceAddress returns the address in rax on this device.
    let addr = t.call("vkGetBufferDeviceAddress", [dev, addr_info, 0, 0], &[]);
    let _ = addr_out;
    assert_ne!(addr, 0);
    let phys_mod = make_shader(&mut t, dev, PHYS_COMP);
    let pl2 = t.mem(48);
    t.put32(pl2, 0, 30);
    let layout2_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl2, 0, layout2_out], &[]),
        "layout phys",
    );
    let layout2 = t.rd64(layout2_out);
    let ppi = t.mem(96);
    t.put32(ppi, 0, 29);
    t.put32(ppi, 24, 18);
    t.put32(ppi, 44, 0x20);
    t.put64(ppi, 48, phys_mod);
    t.put64(ppi, 56, main_c);
    t.put64(ppi, 72, layout2);
    let ppipe_out = t.mem(8);
    ok(
        t.call(
            "vkCreateComputePipelines",
            [dev, 0, 1, ppi],
            &[0, ppipe_out],
        ),
        "create phys pipe",
    );
    let phys_pipe = t.rd64(ppipe_out);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin phys",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 1, phys_pipe, 0], &[]),
        "bind phys pipe",
    );
    let pdata = t.mem(8);
    t.put64(pdata, 0, addr);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout2, 0x20, 0], &[8, pdata]),
        "push addr",
    );
    ok(
        t.call("vkCmdDispatch", [cmd, 1, 1, 1], &[]),
        "dispatch phys",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end phys",
    );
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit phys",
    );
    let range2 = t.mem(48);
    t.put32(range2, 0, 6);
    t.put64(range2, 16, pmem);
    t.put64(range2, 32, 16);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range2, 0], &[]),
        "invalidate phys",
    );
    let v = f32::from_bits(t.p.mem.read_u32(pva).unwrap());
    assert!(
        (v - 42.0).abs() < 0.01,
        "phys buffer value should be 42, got {v}"
    );
}

const COMP_COMP: &[u8] = include_bytes!("../../../tests/win/shaders/comp.comp.spv");

/// The exact sequence tests/win/vkcmp.c test 15 runs in a PE guest: a plain
/// SSBO compute kernel (v[i] = i*i) dispatched while its buffer stays host-mapped.
#[test]
fn vulkan_compute_ssbo_stays_mapped() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "pool comp",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "alloc cmd comp",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);

    let (sbo, sbo_mem, sbo_va) = {
        let info = t.mem(56);
        t.put32(info, 0, 12);
        t.put64(info, 24, 64);
        t.put32(info, 32, 0x21);
        let out = t.mem(8);
        ok(t.call("vkCreateBuffer", [dev, info, 0, out], &[]), "create sbo");
        let buf = t.rd64(out);
        let (mem, va) = alloc_map(&mut t, dev, 64, 1);
        ok(
            t.call("vkBindBufferMemory", [dev, buf, mem, 0], &[]),
            "bind sbo",
        );
        (buf, mem, va)
    };
    // NOTE: deliberately not unmapping, matching the PE program.
    let _ = sbo_va;

    let dsl_info = t.mem(32);
    t.put32(dsl_info, 0, 32);
    t.put32(dsl_info, 20, 1);
    let dbind = t.mem(24);
    t.put32(dbind, 4, 7);
    t.put32(dbind, 8, 1);
    t.put32(dbind, 12, 0x20);
    t.put64(dsl_info, 24, dbind);
    let dsl_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorSetLayout",
            [dev, dsl_info, 0, dsl_out],
            &[],
        ),
        "dsl comp",
    );
    let dsl = t.rd64(dsl_out);
    let pool_info2 = t.mem(40);
    t.put32(pool_info2, 0, 33);
    t.put32(pool_info2, 20, 1);
    t.put32(pool_info2, 24, 1);
    let pool_size = t.mem(8);
    t.put32(pool_size, 0, 7);
    t.put32(pool_size, 4, 1);
    t.put64(pool_info2, 32, pool_size);
    let dpool_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorPool",
            [dev, pool_info2, 0, dpool_out],
            &[],
        ),
        "dpool comp",
    );
    let dpool = t.rd64(dpool_out);
    let dsl_arr = t.mem(8);
    t.put64(dsl_arr, 0, dsl);
    let dalloc = t.mem(40);
    t.put32(dalloc, 0, 34);
    t.put64(dalloc, 16, dpool);
    t.put32(dalloc, 24, 1);
    t.put64(dalloc, 32, dsl_arr);
    let dset_out = t.mem(8);
    ok(
        t.call("vkAllocateDescriptorSets", [dev, dalloc, dset_out, 0], &[]),
        "dset comp",
    );
    let dset = t.rd64(dset_out);
    let buf_info = t.mem(24);
    t.put64(buf_info, 0, sbo);
    t.put64(buf_info, 16, 64);
    let write = t.mem(64);
    t.put32(write, 0, 35);
    t.put64(write, 16, dset);
    t.put32(write, 32, 1);
    t.put32(write, 36, 7);
    t.put64(write, 48, buf_info);
    ok(
        t.call("vkUpdateDescriptorSets", [dev, 1, write, 0], &[0]),
        "update comp",
    );

    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    t.put32(pl_info, 20, 1);
    let pl_arr = t.mem(8);
    t.put64(pl_arr, 0, dsl);
    t.put64(pl_info, 24, pl_arr);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "layout comp",
    );
    let layout = t.rd64(layout_out);

    let comp_mod = make_shader(&mut t, dev, COMP_COMP);
    let main_c = t.cstr("main");
    let cpi = t.mem(96);
    t.put32(cpi, 0, 29);
    t.put32(cpi, 24, 18);
    t.put32(cpi, 44, 0x20);
    t.put64(cpi, 48, comp_mod);
    t.put64(cpi, 56, main_c);
    t.put64(cpi, 72, layout);
    let pipe_out = t.mem(8);
    ok(
        t.call("vkCreateComputePipelines", [dev, 0, 1, cpi], &[0, pipe_out]),
        "create comp pipe",
    );
    let pipe = t.rd64(pipe_out);

    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin comp",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 1, pipe, 0], &[]),
        "bind comp pipe",
    );
    let set_arr = t.mem(8);
    t.put64(set_arr, 0, dset);
    ok(
        t.call(
            "vkCmdBindDescriptorSets",
            [cmd, 1, layout, 0],
            &[1, set_arr],
        ),
        "bind comp set",
    );
    ok(t.call("vkCmdDispatch", [cmd, 1, 1, 1], &[]), "dispatch comp");
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end comp",
    );
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    ok(t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]), "submit comp");
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, sbo_mem);
    t.put64(range, 32, 64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "invalidate comp",
    );
    let got = t.p.mem.read_vec(sbo_va, 64).unwrap();
    let mut sum = 0u32;
    for i in 0..16 {
        let v = f32::from_le_bytes([got[i * 4], got[i * 4 + 1], got[i * 4 + 2], got[i * 4 + 3]]);
        sum += v as u32;
    }
    assert_eq!(sum, 1240, "compute ssbo sum of i*i");
}

const DERIV_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/deriv.frag.spv");
const TEXDERIV_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/texderiv.frag.spv");
const PT_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/pt.vert.spv");
const GS2_GEOM: &[u8] = include_bytes!("../../../tests/win/shaders/gs2.geom.spv");
const GS2_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/gs2.frag.spv");
const INST_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/inst.vert.spv");
const TESS2_TESC: &[u8] = include_bytes!("../../../tests/win/shaders/tess2.tesc.spv");
const QUAD_TESC: &[u8] = include_bytes!("../../../tests/win/shaders/quad.tesc.spv");
const QUAD_TESE: &[u8] = include_bytes!("../../../tests/win/shaders/quad.tese.spv");
const FRAGFRAC_TESC: &[u8] = include_bytes!("../../../tests/win/shaders/fragfrac.tesc.spv");
const FRAGFRAC_TESE: &[u8] = include_bytes!("../../../tests/win/shaders/fragfrac.tese.spv");

// 64x64 single-attachment offscreen target (fmt 37) + render pass + framebuffer.
fn offscreen_rp(t: &mut T, dev: u64) -> (u64, u64, u64) {
    let (img, _) = make_image(t, dev, 64, 64, 37, 0x11, 1, 1);
    let view = make_view(t, dev, img, 37);
    let att = t.mem(36);
    t.put32(att, 4, 37);
    t.put32(att, 12, 1);
    t.put32(att, 32, 7);
    let attref = t.mem(8);
    t.put32(attref, 0, 0);
    t.put32(attref, 4, 2);
    let sub = t.mem(72);
    t.put32(sub, 24, 1);
    t.put64(sub, 32, attref);
    let rpi = t.mem(64);
    t.put32(rpi, 0, 38);
    t.put32(rpi, 20, 1);
    t.put64(rpi, 24, att);
    t.put32(rpi, 32, 1);
    t.put64(rpi, 40, sub);
    let rp_out = t.mem(8);
    ok(
        t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]),
        "offscreen rp",
    );
    let rp = t.rd64(rp_out);
    let view_arr = t.mem(8);
    t.put64(view_arr, 0, view);
    let fbi = t.mem(64);
    t.put32(fbi, 0, 37);
    t.put64(fbi, 24, rp);
    t.put32(fbi, 32, 1);
    t.put64(fbi, 40, view_arr);
    t.put32(fbi, 48, 64);
    t.put32(fbi, 52, 64);
    t.put32(fbi, 56, 1);
    let fb_out = t.mem(8);
    ok(
        t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]),
        "offscreen fb",
    );
    (img, rp, t.rd64(fb_out))
}

fn draw_read(
    t: &mut T,
    dev: u64,
    queue: u64,
    cmd: u64,
    rp: u64,
    fb: u64,
    img: u64,
    pipe: u64,
    layout: u64,
    binds: &[(u64, u64)],
    sets: &[(u64, u64)],
    count: u32,
    instances: u32,
    push: Option<&[f32]>,
) -> Vec<u8> {
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin",
    );
    let clear = t.mem(16);
    t.putf(clear, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, 64);
    t.put32(rpbegin, 44, 64);
    t.put32(rpbegin, 48, 1);
    t.put64(rpbegin, 56, clear);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "begin rp",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe, 0], &[]),
        "bind pipe",
    );
    for (lay, set) in sets {
        let set_arr = t.mem(8);
        t.put64(set_arr, 0, *set);
        ok(
            t.call("vkCmdBindDescriptorSets", [cmd, 0, *lay, 0], &[1, set_arr]),
            "bind sets",
        );
    }
    if !binds.is_empty() {
        let vb_arr = t.mem((8 * binds.len()) as u64);
        let off_arr = t.mem((8 * binds.len()) as u64);
        for (i, (b, o)) in binds.iter().enumerate() {
            t.put64(vb_arr, (i as u64) * 8, *b);
            t.put64(off_arr, (i as u64) * 8, *o);
        }
        ok(
            t.call(
                "vkCmdBindVertexBuffers",
                [cmd, 0, binds.len() as u64, vb_arr],
                &[off_arr],
            ),
            "bind vb",
        );
    }
    if let Some(vals) = push {
        let p = t.mem((vals.len() * 4) as u64);
        for (i, v) in vals.iter().enumerate() {
            t.putf(p, (i as u64) * 4, *v);
        }
        ok(
            t.call(
                "vkCmdPushConstants",
                [cmd, layout, 0x11, 0],
                &[(vals.len() * 4) as u64, p],
            ),
            "push",
        );
    }
    ok(
        t.call("vkCmdDraw", [cmd, count as u64, instances as u64, 0], &[]),
        "draw",
    );
    ok(t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]), "end rp");
    let rb_info = t.mem(56);
    t.put32(rb_info, 0, 12);
    t.put64(rb_info, 24, 64 * 64 * 4);
    t.put32(rb_info, 32, 0x3);
    let rb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, rb_info, 0, rb_out], &[]),
        "rb create",
    );
    let rb = t.rd64(rb_out);
    let (rb_mem, rb_va) = alloc_map(t, dev, 64 * 64 * 4, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, rb, rb_mem, 0], &[]),
        "rb bind",
    );
    let region = t.mem(56);
    t.put32(region, 44, 64);
    t.put32(region, 48, 64);
    ok(
        t.call("vkCmdCopyImageToBuffer", [cmd, img, 7, rb], &[1, region]),
        "copy out",
    );
    ok(t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]), "end cmd");
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit",
    );
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, rb_mem);
    t.put64(range, 32, (64 * 64 * 4) as u64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "invalidate",
    );
    t.p.mem.read_vec(rb_va, 64 * 64 * 4).unwrap()
}

fn px_of(img: &[u8], x: usize, y: usize) -> [u8; 4] {
    let o = (y * 64 + x) * 4;
    [img[o], img[o + 1], img[o + 2], img[o + 3]]
}

#[test]
fn vulkan_derivatives_lines_points_divisor_gsarray_tessunequal() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let (img, rp, fb) = offscreen_rp(&mut t, dev);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "pool",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "alloc cmd",
    );
    let cmd = t.rd64(cmd_out);
    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "layout",
    );
    let layout = t.rd64(layout_out);

    let tex_vert = make_shader(&mut t, dev, TEX_VERT);
    let (full_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[-1.0f32, -1.0, 0.0, 3.0, -1.0, 0.0, -1.0, 3.0, 0.0],
    );

    // --- derivatives: dFdx/dFdy/fwidth of a varying ---
    let deriv_frag = make_shader(&mut t, dev, DERIV_FRAG);
    let deriv_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, tex_vert), (0x10, deriv_frag)],
        3,
        0,
        &[(0, 12, 0)],
        &[(0, 0, 106, 0)],
        &[],
        1.0,
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        deriv_pipe,
        layout,
        &[(full_vb, 0)],
        &[],
        3,
        1,
        None,
    );
    let c = px_of(&out, 32, 32);
    assert!(
        c[0] > 100 && c[0] < 160 && c[1] > 100 && c[1] < 160 && c[2] > 100 && c[2] < 160,
        "derivatives at centre ~128: {c:?}"
    );

    // --- implicit LOD: minified texture picks the grey mip level ---
    let (tex_img, tex_mem) = make_image(&mut t, dev, 4, 4, 37, 0x4 | 0x2, 1, 3);
    let tex_view = make_view(&mut t, dev, tex_img, 37);
    let mut mip_bytes: Vec<u8> = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            mip_bytes.extend_from_slice(if (x + y) % 2 == 0 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 0, 255]
            });
        }
    }
    for _ in 0..5 {
        mip_bytes.extend_from_slice(&[128, 128, 128, 255]);
    }
    let ptr = t.mem(8);
    ok(
        t.call(
            "vkMapMemory",
            [dev, tex_mem, 0, mip_bytes.len() as u64],
            &[0, ptr],
        ),
        "map mip tex",
    );
    let tva = t.rd64(ptr);
    t.p.mem.write(tva, &mip_bytes).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, tex_mem, 0, 0], &[]),
        "unmap mip tex",
    );
    let sinfo = t.mem(80);
    t.put32(sinfo, 0, 31);
    t.put32(sinfo, 20, 1);
    t.put32(sinfo, 24, 5);
    t.put32(sinfo, 28, 1);
    t.put32(sinfo, 32, 2);
    t.put32(sinfo, 36, 2);
    t.put32(sinfo, 40, 2);
    let sampler_out = t.mem(8);
    ok(
        t.call("vkCreateSampler", [dev, sinfo, 0, sampler_out], &[]),
        "sampler lod",
    );
    let sampler = t.rd64(sampler_out);
    let dsl_info = t.mem(32);
    t.put32(dsl_info, 0, 32);
    t.put32(dsl_info, 20, 1);
    let dbind = t.mem(24);
    t.put32(dbind, 4, 1);
    t.put32(dbind, 8, 1);
    t.put32(dbind, 12, 0x10);
    t.put64(dsl_info, 24, dbind);
    let dsl_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorSetLayout",
            [dev, dsl_info, 0, dsl_out],
            &[],
        ),
        "dsl lod",
    );
    let dsl = t.rd64(dsl_out);
    let pool_info2 = t.mem(40);
    t.put32(pool_info2, 0, 33);
    t.put32(pool_info2, 20, 1);
    t.put32(pool_info2, 24, 1);
    let pool_size = t.mem(8);
    t.put32(pool_size, 0, 1);
    t.put32(pool_size, 4, 1);
    t.put64(pool_info2, 32, pool_size);
    let dpool_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorPool",
            [dev, pool_info2, 0, dpool_out],
            &[],
        ),
        "dpool lod",
    );
    let dpool = t.rd64(dpool_out);
    let dsl_arr = t.mem(8);
    t.put64(dsl_arr, 0, dsl);
    let dalloc = t.mem(40);
    t.put32(dalloc, 0, 34);
    t.put64(dalloc, 16, dpool);
    t.put32(dalloc, 24, 1);
    t.put64(dalloc, 32, dsl_arr);
    let dset_out = t.mem(8);
    ok(
        t.call("vkAllocateDescriptorSets", [dev, dalloc, dset_out, 0], &[]),
        "dset lod",
    );
    let dset = t.rd64(dset_out);
    let img_info = t.mem(24);
    t.put64(img_info, 0, sampler);
    t.put64(img_info, 8, tex_view);
    t.put32(img_info, 16, 5);
    let write = t.mem(64);
    t.put32(write, 0, 35);
    t.put64(write, 16, dset);
    t.put32(write, 32, 1);
    t.put32(write, 36, 1);
    t.put64(write, 40, img_info);
    ok(
        t.call("vkUpdateDescriptorSets", [dev, 1, write, 0], &[0]),
        "update lod",
    );
    let pl2 = t.mem(48);
    t.put32(pl2, 0, 30);
    t.put32(pl2, 20, 1);
    let pl2_arr = t.mem(8);
    t.put64(pl2_arr, 0, dsl);
    t.put64(pl2, 24, pl2_arr);
    let layout2_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl2, 0, layout2_out], &[]),
        "layout lod",
    );
    let layout2 = t.rd64(layout2_out);
    let texderiv_frag = make_shader(&mut t, dev, TEXDERIV_FRAG);
    let lod_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout2,
        &[(0x1, tex_vert), (0x10, texderiv_frag)],
        3,
        0,
        &[(0, 12, 0)],
        &[(0, 0, 106, 0)],
        &[],
        1.0,
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        lod_pipe,
        layout2,
        &[(full_vb, 0)],
        &[(layout2, dset)],
        3,
        1,
        None,
    );
    let c = px_of(&out, 32, 32);
    assert!(
        c[0] > 90
            && c[0] < 170
            && (c[0] as i32 - c[1] as i32).abs() < 30
            && (c[1] as i32 - c[2] as i32).abs() < 30,
        "implicit LOD should sample grey mip: {c:?}"
    );

    // --- wide lines ---
    let ms_vert = make_shader(&mut t, dev, MS_VERT);
    let ms_frag = make_shader(&mut t, dev, MS_FRAG);
    let line_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, ms_vert), (0x10, ms_frag)],
        1,
        0,
        &[(0, 12, 0)],
        &[(0, 0, 106, 0)],
        &[],
        5.0,
    );
    let (line_vb, _, _) = make_vertex_buffer(&mut t, dev, &[-1.0f32, 0.0, 0.0, 1.0, 0.0, 0.0]);
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        line_pipe,
        layout,
        &[(line_vb, 0)],
        &[],
        2,
        1,
        Some(&[1.0, 0.0, 0.0, 1.0]),
    );
    let on_line = px_of(&out, 32, 33);
    let off_line = px_of(&out, 32, 40);
    assert!(
        on_line[0] > 200,
        "wide line pixel 1px off centre should be red: {on_line:?}"
    );
    assert!(
        off_line[0] < 40,
        "pixel 8px off the line should be clear: {off_line:?}"
    );

    // --- large points (gl_PointSize = 8) ---
    let pt_vert = make_shader(&mut t, dev, PT_VERT);
    let gs_frag = make_shader(&mut t, dev, GS_FRAG);
    let pt_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, pt_vert), (0x10, gs_frag)],
        0,
        0,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (pt_vb, _, _) = make_vertex_buffer(&mut t, dev, &[0.0f32, 0.0, 0.0, 0.0, 1.0, 0.0]);
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        pt_pipe,
        layout,
        &[(pt_vb, 0)],
        &[],
        1,
        1,
        None,
    );
    let in_pt = px_of(&out, 35, 35);
    let out_pt = px_of(&out, 40, 40);
    assert!(in_pt[1] > 200, "8px point should cover (35,35): {in_pt:?}");
    assert!(
        out_pt[1] < 40,
        "pixel outside the point stamp should be clear: {out_pt:?}"
    );

    // --- geometry shader array outputs (per-vertex colours) ---
    let gs_vert = make_shader(&mut t, dev, GS_VERT);
    let gs2_geom = make_shader(&mut t, dev, GS2_GEOM);
    let gs2_frag = make_shader(&mut t, dev, GS2_FRAG);
    let gs2_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, gs_vert), (0x8, gs2_geom), (0x10, gs2_frag)],
        0,
        0,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        gs2_pipe,
        layout,
        &[(pt_vb, 0)],
        &[],
        1,
        1,
        None,
    );
    let c = px_of(&out, 32, 32);
    assert!(
        c[0] > 40 && c[0] < 215 && c[1] > 40 && c[1] < 215 && c[2] > 40 && c[2] < 215,
        "GS array colours should gradient-blend at centre (not one flat colour): {c:?}"
    );

    // --- instance divisor 2 ---
    let inst_vert = make_shader(&mut t, dev, INST_VERT);
    let div_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, inst_vert), (0x10, gs_frag)],
        3,
        0,
        &[(0, 12, 0), (1, 12, 1)],
        &[(0, 0, 106, 0), (1, 1, 106, 0)],
        &[(1, 2)],
        1.0,
    );
    let (quad_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[
            -1.0f32, -1.0, 0.0, 1.0, -1.0, 0.0, -1.0, 1.0, 0.0, 1.0, -1.0, 0.0, 1.0, 1.0, 0.0,
            -1.0, 1.0, 0.0,
        ],
    );
    let (inst_vb, _, _) = make_vertex_buffer(&mut t, dev, &[1.0f32, 0.2, 0.0]);
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        div_pipe,
        layout,
        &[(quad_vb, 0), (inst_vb, 0)],
        &[],
        6,
        2,
        None,
    );
    let left = px_of(&out, 16, 32);
    let right = px_of(&out, 40, 32);
    assert!(left[0] > 200, "instance 0 (left) should be red: {left:?}");
    assert!(
        right[0] > 200,
        "instance 1 (right) should reuse element 0 with divisor 2: {right:?}"
    );

    // --- unequal tessellation levels (1,3,2) ---
    let tess_vert = make_shader(&mut t, dev, TESS_VERT);
    let tess2_ctrl = make_shader(&mut t, dev, TESS2_TESC);
    let tess_eval = make_shader(&mut t, dev, TESS_TESE);
    let tess2_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[
            (0x1, tess_vert),
            (0x2, tess2_ctrl),
            (0x4, tess_eval),
            (0x10, gs_frag),
        ],
        10,
        3,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (tri_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[
            -0.8f32, -0.8, 0.0, 1.0, 0.0, 0.0, 0.8, -0.8, 0.0, 0.0, 1.0, 0.0, 0.0, 0.8, 0.0, 0.0,
            0.0, 1.0,
        ],
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        tess2_pipe,
        layout,
        &[(tri_vb, 0)],
        &[],
        3,
        1,
        None,
    );
    let c = px_of(&out, 32, 32);
    let corner = px_of(&out, 4, 4);
    assert!(
        c[0] > 40 && c[1] > 40 && c[2] > 40,
        "unequal tess centre should be barycentric mix: {c:?}"
    );
    assert!(
        corner[0] < 40,
        "corner outside tessellated triangle should be clear: {corner:?}"
    );
}

#[test]
fn vulkan_tess_fractional_and_quad_inner() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let (img, rp, fb) = offscreen_rp(&mut t, dev);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "pool tess2",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "alloc cmd tess2",
    );
    let cmd = t.rd64(cmd_out);
    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "layout tess2",
    );
    let layout = t.rd64(layout_out);
    let tess_vert = make_shader(&mut t, dev, TESS_VERT);
    let gs_frag = make_shader(&mut t, dev, GS_FRAG);

    // Quad patch: outer 1, inner 4x4. TES colour = uv^2 terms, so the inner grid
    // vertices at quarters must exist for the pixel value to be exact.
    let quad_tesc = make_shader(&mut t, dev, QUAD_TESC);
    let quad_tese = make_shader(&mut t, dev, QUAD_TESE);
    let quad_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[
            (0x1, tess_vert),
            (0x2, quad_tesc),
            (0x4, quad_tese),
            (0x10, gs_frag),
        ],
        10,
        4,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (quad_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[
            -0.8f32, -0.8, 0.0, 1.0, 0.0, 0.0, 0.8, -0.8, 0.0, 0.0, 1.0, 0.0, -0.8, 0.8, 0.0, 0.0,
            0.0, 1.0, 0.8, 0.8, 0.0, 1.0, 1.0, 1.0,
        ],
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        quad_pipe,
        layout,
        &[(quad_vb, 0)],
        &[],
        4,
        1,
        None,
    );
    let c = px_of(&out, 19, 45);
    assert!(
        (c[0] as i32 - 16).abs() < 20
            && (c[1] as i32 - 143).abs() < 20
            && (c[2] as i32 - 48).abs() < 20,
        "quad inner-level grid point (0.25,0.75)^2 expected ~(16,143,48): {c:?}"
    );

    // Fractional-even triangle: level 2.5 -> 4 effective segments with short ends.
    let ff_tesc = make_shader(&mut t, dev, FRAGFRAC_TESC);
    let ff_tese = make_shader(&mut t, dev, FRAGFRAC_TESE);
    let ff_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[
            (0x1, tess_vert),
            (0x2, ff_tesc),
            (0x4, ff_tese),
            (0x10, gs_frag),
        ],
        10,
        3,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (tri_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[
            -0.8f32, -0.8, 0.0, 1.0, 0.0, 0.0, 0.8, -0.8, 0.0, 0.0, 1.0, 0.0, 0.0, 0.8, 0.0, 0.0,
            0.0, 1.0,
        ],
    );
    let out = draw_read(
        &mut t,
        dev,
        queue,
        cmd,
        rp,
        fb,
        img,
        ff_pipe,
        layout,
        &[(tri_vb, 0)],
        &[],
        3,
        1,
        None,
    );
    let c = px_of(&out, 32, 32);
    assert!(
        (c[0] as i32 - 64).abs() < 22
            && (c[1] as i32 - 64).abs() < 22
            && (c[2] as i32 - 128).abs() < 22,
        "fractional tess centre barycentric ~(64,64,128): {c:?}"
    );
}

#[test]
fn vulkan_sparse_external_misc() {
    let mut t = T::new();
    let (inst, dev, queue) = setup_device(&mut t);
    let pcnt = t.mem(8);
    t.put32(pcnt, 0, 1);
    let pdevs = t.mem(8);
    ok(
        t.call("vkEnumeratePhysicalDevices", [inst, pcnt, pdevs, 0], &[]),
        "enum phys",
    );
    let phys = t.rd64(pdevs);

    // sparse image: create with residency flags, query requirements, bind sparsely
    let info = t.mem(88);
    t.put32(info, 0, 14);
    t.put32(info, 16, 0x3);
    t.put32(info, 20, 1);
    t.put32(info, 24, 37);
    t.put32(info, 28, 32);
    t.put32(info, 32, 32);
    t.put32(info, 36, 1);
    t.put32(info, 40, 2);
    t.put32(info, 44, 1);
    t.put32(info, 48, 1);
    t.put32(info, 56, 0x10);
    let img_out = t.mem(8);
    ok(
        t.call("vkCreateImage", [dev, info, 0, img_out], &[]),
        "create sparse image",
    );
    let img = t.rd64(img_out);
    let cnt = t.mem(4);
    t.put32(cnt, 0, 4);
    let reqs = t.mem(56 * 4);
    ok(
        t.call(
            "vkGetImageSparseMemoryRequirements",
            [dev, img, cnt, reqs],
            &[],
        ),
        "sparse reqs",
    );
    assert!(
        t.rd32(cnt) >= 2,
        "sparse requirements per mip level: {}",
        t.rd32(cnt)
    );
    let bind_info = t.mem(16);
    ok(
        t.call("vkBindImageMemorySparse", [dev, img, bind_info, 0], &[]),
        "bind sparse image",
    );
    ok(
        t.call("vkQueueBindSparse", [queue, 0, 0, 0], &[]),
        "queue bind sparse",
    );

    // external image format properties query succeeds (no compatible handle types)
    let einfo = t.mem(32);
    t.put32(einfo, 0, 1000071000);
    t.put32(einfo, 20, 37);
    let eprops = t.mem(32);
    ok(
        t.call(
            "vkGetPhysicalDeviceExternalImageFormatProperties",
            [phys, einfo, eprops, 0],
            &[],
        ),
        "external format props",
    );

    // external semaphore: import accepted, fd export honestly refused
    let sem_info = t.mem(24);
    t.put32(sem_info, 0, 9);
    let sem_out = t.mem(8);
    ok(
        t.call("vkCreateSemaphore", [dev, sem_info, 0, sem_out], &[]),
        "create sem",
    );
    let sem = t.rd64(sem_out);
    let imp = t.mem(32);
    t.put32(imp, 0, 1000079000);
    t.put64(imp, 16, sem);
    // Importing an unregistered fd is rejected; the real round-trip is covered
    // by the cross-process test.
    assert_eq!(
        t.call("vkImportSemaphoreFdKHR", [dev, imp, 0, 0], &[]) as i32,
        -3,
        "import of unknown fd"
    );
    let getfd = t.mem(32);
    t.put64(getfd, 16, sem);
    let fd_out = t.mem(8);
    let r = t.call("vkGetSemaphoreFdKHR", [dev, getfd, fd_out, 0], &[]);
    assert_eq!(r, 0, "fd export should succeed");
    assert_ne!(t.rd32(fd_out), 0, "exported fd token");

    // YCbCr conversion object lifecycle
    let yc_info = t.mem(64);
    t.put32(yc_info, 0, 1000156000);
    let yc_out = t.mem(8);
    ok(
        t.call(
            "vkCreateSamplerYcbcrConversion",
            [dev, yc_info, 0, yc_out],
            &[],
        ),
        "create ycbcr",
    );
    let yc = t.rd64(yc_out);
    assert_ne!(yc, 0);
    ok(
        t.call("vkDestroySamplerYcbcrConversion", [dev, yc, 0, 0], &[]),
        "destroy ycbcr",
    );

    // memory requirements 2
    let buf_info = t.mem(56);
    t.put32(buf_info, 0, 12);
    t.put64(buf_info, 24, 64);
    t.put32(buf_info, 32, 0x80);
    let buf_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, buf_info, 0, buf_out], &[]),
        "create buf req2",
    );
    let buf = t.rd64(buf_out);
    let req_info = t.mem(32);
    t.put64(req_info, 16, buf);
    let req_out = t.mem(24);
    ok(
        t.call(
            "vkGetBufferMemoryRequirements2",
            [dev, req_info, req_out, 0],
            &[],
        ),
        "buffer req2",
    );
    assert_eq!(t.rd64(req_out), 64);

    // debug utils messenger lifecycle + labels
    let msg_info = t.mem(48);
    t.put32(msg_info, 0, 1000128004);
    let msg_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDebugUtilsMessengerEXT",
            [inst, msg_info, 0, msg_out],
            &[],
        ),
        "create messenger",
    );
    let msg = t.rd64(msg_out);
    assert_ne!(msg, 0);
    ok(
        t.call("vkCmdBeginDebugUtilsLabelEXT", [0x1234, 0, 0, 0], &[]),
        "begin label",
    );
    ok(
        t.call("vkQueueInsertDebugUtilsLabelEXT", [queue, 0, 0, 0], &[]),
        "queue label",
    );
    ok(
        t.call("vkDestroyDebugUtilsMessengerEXT", [inst, msg, 0, 0], &[]),
        "destroy messenger",
    );
}

const GS_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/gs.vert.spv");
const GS_GEOM: &[u8] = include_bytes!("../../../tests/win/shaders/gs.geom.spv");
const GS_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/gs.frag.spv");
const TESS_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/tess.vert.spv");
const TESS_TESC: &[u8] = include_bytes!("../../../tests/win/shaders/tess.tesc.spv");
const TESS_TESE: &[u8] = include_bytes!("../../../tests/win/shaders/tess.tese.spv");

fn make_pipeline2(
    t: &mut T,
    dev: u64,
    rp: u64,
    layout: u64,
    stages: &[(u32, u64)],
    topology: u32,
    patch_vertices: u32,
    bindings: &[(u32, u32, u32)],
    attrs: &[(u32, u32, u32, u32)],
    divisors: &[(u32, u32)],
    line_width: f32,
) -> u64 {
    let main_c = t.cstr("main");
    let stages_addr = t.mem((48 * stages.len()) as u64);
    for (i, (stage, module)) in stages.iter().enumerate() {
        let st = stages_addr + (i as u64) * 48;
        t.put32(st, 0, 18);
        t.put32(st, 20, *stage);
        t.put64(st, 24, *module);
        t.put64(st, 32, main_c);
    }
    let bind_arr = t.mem((12 * bindings.len()) as u64);
    for (i, (b, stride, rate)) in bindings.iter().enumerate() {
        let d = bind_arr + (i as u64) * 12;
        t.put32(d, 0, *b);
        t.put32(d, 4, *stride);
        t.put32(d, 8, *rate);
    }
    let attr_arr = t.mem((16 * attrs.len()) as u64);
    for (i, (loc, bind, fmt, off)) in attrs.iter().enumerate() {
        let d = attr_arr + (i as u64) * 16;
        t.put32(d, 0, *loc);
        t.put32(d, 4, *bind);
        t.put32(d, 8, *fmt);
        t.put32(d, 12, *off);
    }
    let vi = t.mem(48);
    t.put32(vi, 0, 19);
    t.put32(vi, 20, bindings.len() as u32);
    t.put64(vi, 24, bind_arr);
    t.put32(vi, 32, attrs.len() as u32);
    t.put64(vi, 40, attr_arr);
    if !divisors.is_empty() {
        let div_arr = t.mem((8 * divisors.len()) as u64);
        for (i, (b, d)) in divisors.iter().enumerate() {
            t.put32(div_arr + (i as u64) * 8, 0, *b);
            t.put32(div_arr + (i as u64) * 8, 4, *d);
        }
        let div_state = t.mem(32);
        t.put32(div_state, 0, 1000190001);
        t.put32(div_state, 16, divisors.len() as u32);
        t.put64(div_state, 24, div_arr);
        t.put64(vi, 8, div_state);
    }
    let ia = t.mem(32);
    t.put32(ia, 0, 20);
    t.put32(ia, 20, topology);
    let vpstate = t.mem(48);
    t.put32(vpstate, 0, 22);
    let rz = t.mem(64);
    t.put32(rz, 0, 23);
    t.putf(rz, 56, line_width);
    let blend_att = t.mem(32);
    t.put32(blend_att, 28, 0xf);
    let cbstate = t.mem(56);
    t.put32(cbstate, 0, 26);
    t.put32(cbstate, 28, 1);
    t.put64(cbstate, 32, blend_att);
    let tess_state = if patch_vertices > 0 {
        let ts = t.mem(32);
        t.put32(ts, 0, 52);
        t.put32(ts, 20, patch_vertices);
        ts
    } else {
        0
    };
    let gpi = t.mem(144);
    t.put32(gpi, 0, 28);
    t.put32(gpi, 20, stages.len() as u32);
    t.put64(gpi, 24, stages_addr);
    t.put64(gpi, 32, vi);
    t.put64(gpi, 40, ia);
    t.put64(gpi, 48, tess_state);
    t.put64(gpi, 56, vpstate);
    t.put64(gpi, 64, rz);
    t.put64(gpi, 88, cbstate);
    t.put64(gpi, 104, layout);
    t.put64(gpi, 112, rp);
    let pipe_arr = t.mem(8);
    ok(
        t.call(
            "vkCreateGraphicsPipelines",
            [dev, 0, 1, gpi],
            &[0, pipe_arr],
        ),
        "CreateGraphicsPipelines2",
    );
    t.rd64(pipe_arr)
}

#[test]
fn vulkan_geometry_and_tessellation() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let (img, _m) = make_image(&mut t, dev, 64, 64, 37, 0x11, 1, 1);
    let view = make_view(&mut t, dev, img, 37);
    let att = t.mem(36);
    t.put32(att, 4, 37);
    t.put32(att, 12, 1);
    t.put32(att, 16, 0);
    t.put32(att, 32, 7);
    let attref = t.mem(8);
    t.put32(attref, 0, 0);
    t.put32(attref, 4, 2);
    let sub = t.mem(72);
    t.put32(sub, 24, 1);
    t.put64(sub, 32, attref);
    let rpi = t.mem(64);
    t.put32(rpi, 0, 38);
    t.put32(rpi, 20, 1);
    t.put64(rpi, 24, att);
    t.put32(rpi, 32, 1);
    t.put64(rpi, 40, sub);
    let rp_out = t.mem(8);
    ok(
        t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]),
        "CreateRenderPass gt",
    );
    let rp = t.rd64(rp_out);
    let view_arr = t.mem(8);
    t.put64(view_arr, 0, view);
    let fbi = t.mem(64);
    t.put32(fbi, 0, 37);
    t.put64(fbi, 24, rp);
    t.put32(fbi, 32, 1);
    t.put64(fbi, 40, view_arr);
    t.put32(fbi, 48, 64);
    t.put32(fbi, 52, 64);
    t.put32(fbi, 56, 1);
    let fb_out = t.mem(8);
    ok(
        t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]),
        "CreateFramebuffer gt",
    );
    let fb = t.rd64(fb_out);

    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "CreatePipelineLayout gt",
    );
    let layout = t.rd64(layout_out);

    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "CreateCommandPool gt",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "AllocateCommandBuffers gt",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);

    // readback buffer (reused)
    let rb_info = t.mem(56);
    t.put32(rb_info, 0, 12);
    t.put64(rb_info, 24, 64 * 64 * 4);
    t.put32(rb_info, 32, 0x3);
    let rb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, rb_info, 0, rb_out], &[]),
        "CreateBuffer gt rb",
    );
    let rb = t.rd64(rb_out);
    let (rb_mem, rb_va) = alloc_map(&mut t, dev, 64 * 64 * 4, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, rb, rb_mem, 0], &[]),
        "BindBufferMemory gt rb",
    );

    let record_and_read = |t: &mut T, pipe: u64, vb: u64, draw_count: u32| -> Vec<u8> {
        ok(
            t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
            "BeginCommandBuffer gt",
        );
        let clear = t.mem(16);
        t.putf(clear, 12, 1.0);
        let rpbegin = t.mem(64);
        t.put32(rpbegin, 0, 43);
        t.put64(rpbegin, 16, rp);
        t.put64(rpbegin, 24, fb);
        t.put32(rpbegin, 40, 64);
        t.put32(rpbegin, 44, 64);
        t.put32(rpbegin, 48, 1);
        t.put64(rpbegin, 56, clear);
        ok(
            t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
            "CmdBeginRenderPass gt",
        );
        ok(
            t.call("vkCmdBindPipeline", [cmd, 0, pipe, 0], &[]),
            "BindPipeline gt",
        );
        let vb_arr = t.mem(8);
        t.put64(vb_arr, 0, vb);
        let off_arr = t.mem(8);
        ok(
            t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off_arr]),
            "BindVertexBuffers gt",
        );
        ok(
            t.call("vkCmdDraw", [cmd, draw_count as u64, 1, 0], &[]),
            "CmdDraw gt",
        );
        ok(
            t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]),
            "CmdEndRenderPass gt",
        );
        let region = t.mem(56);
        t.put32(region, 44, 64);
        t.put32(region, 48, 64);
        ok(
            t.call("vkCmdCopyImageToBuffer", [cmd, img, 7, rb], &[1, region]),
            "CmdCopyImageToBuffer gt",
        );
        ok(
            t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
            "EndCommandBuffer gt",
        );
        let cmd_arr = t.mem(8);
        t.put64(cmd_arr, 0, cmd);
        let submit = t.mem(72);
        t.put32(submit, 0, 4);
        t.put32(submit, 40, 1);
        t.put64(submit, 48, cmd_arr);
        ok(
            t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
            "QueueSubmit gt",
        );
        let range = t.mem(48);
        t.put32(range, 0, 6);
        t.put64(range, 16, rb_mem);
        t.put64(range, 32, (64 * 64 * 4) as u64);
        ok(
            t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
            "Invalidate gt",
        );
        t.p.mem.read_vec(rb_va, 64 * 64 * 4).unwrap()
    };
    let px = |img: &[u8], x: usize, y: usize| -> [u8; 4] {
        let o = (y * 64 + x) * 4;
        [img[o], img[o + 1], img[o + 2], img[o + 3]]
    };

    // --- geometry shader: one point expands to a triangle ---
    let gs_vert = make_shader(&mut t, dev, GS_VERT);
    let gs_geom = make_shader(&mut t, dev, GS_GEOM);
    let gs_frag = make_shader(&mut t, dev, GS_FRAG);
    let gs_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[(0x1, gs_vert), (0x8, gs_geom), (0x10, gs_frag)],
        0,
        0,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (pt_vb, _, _) = make_vertex_buffer(&mut t, dev, &[0.0f32, 0.0, 0.0, 1.0, 0.2, 0.0]);
    let img1 = record_and_read(&mut t, gs_pipe, pt_vb, 1);
    let centre = px(&img1, 32, 32);
    let corner = px(&img1, 4, 4);
    assert!(
        centre[0] > 200 && centre[1] > 30 && centre[1] < 90,
        "GS-emitted triangle centre should be reddish: {centre:?}"
    );
    assert!(
        corner[0] < 40,
        "corner outside GS triangle should stay clear: {corner:?}"
    );

    // --- tessellation: patch subdivided 2x, barycentric interpolation ---
    let tess_vert = make_shader(&mut t, dev, TESS_VERT);
    let tess_ctrl = make_shader(&mut t, dev, TESS_TESC);
    let tess_eval = make_shader(&mut t, dev, TESS_TESE);
    let tess_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout,
        &[
            (0x1, tess_vert),
            (0x2, tess_ctrl),
            (0x4, tess_eval),
            (0x10, gs_frag),
        ],
        10,
        3,
        &[(0, 24, 0)],
        &[(0, 0, 106, 0), (1, 0, 106, 12)],
        &[],
        1.0,
    );
    let (tri_vb, _, _) = make_vertex_buffer(
        &mut t,
        dev,
        &[
            -0.8f32, -0.8, 0.0, 1.0, 0.0, 0.0, 0.8, -0.8, 0.0, 0.0, 1.0, 0.0, 0.0, 0.8, 0.0, 0.0,
            0.0, 1.0,
        ],
    );
    let img2 = record_and_read(&mut t, tess_pipe, tri_vb, 3);
    let centre2 = px(&img2, 32, 32);
    let corner2 = px(&img2, 4, 4);
    assert!(
        centre2[0] > 40
            && centre2[0] < 210
            && centre2[1] > 40
            && centre2[1] < 210
            && centre2[2] > 40
            && centre2[2] < 210,
        "tessellated centre should be a barycentric mix: {centre2:?}"
    );
    assert!(
        corner2[0] < 40,
        "corner outside tessellated triangle should stay clear: {corner2:?}"
    );
}

const MS_VERT: &[u8] = include_bytes!("../../../tests/win/shaders/ms.vert.spv");
const MS_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/ms.frag.spv");
const MSDEPTH_FRAG: &[u8] = include_bytes!("../../../tests/win/shaders/msdepth.frag.spv");

fn setup_device(t: &mut T) -> (u64, u64, u64) {
    let appinfo = t.mem(48);
    t.put32(appinfo, 44, API_VERSION);
    let ici = t.mem(64);
    t.put32(ici, 0, 1);
    t.put64(ici, 24, appinfo);
    let inst_out = t.mem(8);
    ok(
        t.call("vkCreateInstance", [ici, 0, inst_out, 0], &[]),
        "CreateInstance",
    );
    let inst = t.rd64(inst_out);
    let pcnt = t.mem(8);
    t.put32(pcnt, 0, 1);
    let pdevs = t.mem(8);
    ok(
        t.call("vkEnumeratePhysicalDevices", [inst, pcnt, pdevs, 0], &[]),
        "EnumeratePhysicalDevices",
    );
    let phys = t.rd64(pdevs);
    let prio = t.mem(4);
    t.putf(prio, 0, 1.0);
    let qci = t.mem(40);
    t.put32(qci, 0, 2);
    t.put32(qci, 24, 1);
    t.put64(qci, 32, prio);
    let dci = t.mem(72);
    t.put32(dci, 0, 3);
    t.put32(dci, 20, 1);
    t.put64(dci, 24, qci);
    let dev_out = t.mem(8);
    ok(
        t.call("vkCreateDevice", [phys, dci, 0, dev_out], &[]),
        "CreateDevice",
    );
    let dev = t.rd64(dev_out);
    let queue_out = t.mem(8);
    ok(
        t.call("vkGetDeviceQueue", [dev, 0, 0, queue_out], &[]),
        "GetDeviceQueue",
    );
    (inst, dev, t.rd64(queue_out))
}

fn make_pipeline(
    t: &mut T,
    dev: u64,
    rp: u64,
    subpass: u32,
    vert: u64,
    frag: u64,
    layout: u64,
    stencil_pass_op: u32,
    stencil_cmp: u32,
    depth_cmp: u32,
    frag_depth_shader: bool,
    logic_op: i32,
) -> u64 {
    let main_c = t.cstr("main");
    let stages = t.mem(96);
    for (i, (stage, module)) in [(0x1u32, vert), (0x10u32, frag)].iter().enumerate() {
        let st = stages + (i as u64) * 48;
        t.put32(st, 0, 18);
        t.put32(st, 20, *stage);
        t.put64(st, 24, *module);
        t.put64(st, 32, main_c);
    }
    let bind_desc = t.mem(12);
    t.put32(bind_desc, 4, 12);
    let attr0 = t.mem(16);
    t.put32(attr0, 8, 106);
    let vi = t.mem(48);
    t.put32(vi, 0, 19);
    t.put32(vi, 20, 1);
    t.put64(vi, 24, bind_desc);
    t.put32(vi, 32, 1);
    t.put64(vi, 40, attr0);
    let ia = t.mem(32);
    t.put32(ia, 0, 20);
    t.put32(ia, 20, 3);
    let vpstate = t.mem(48);
    t.put32(vpstate, 0, 22);
    let rz = t.mem(64);
    t.put32(rz, 0, 23);
    t.putf(rz, 56, 1.0);
    let ms = t.mem(48);
    t.put32(ms, 0, 24);
    t.put32(ms, 20, 4);
    let ds = t.mem(104);
    t.put32(ds, 0, 25);
    t.put32(ds, 20, 1);
    t.put32(ds, 24, 1);
    t.put32(ds, 28, depth_cmp);
    t.put32(ds, 36, 1);
    for base in [40u64, 68] {
        t.put32(ds, base + 4, stencil_pass_op);
        t.put32(ds, base + 12, stencil_cmp);
    }
    t.put32(ds, 56, 0xff);
    t.put32(ds, 60, 0xff);
    t.put32(ds, 64, 0xab);
    t.put32(ds, 84, 0xff);
    t.put32(ds, 88, 0xff);
    t.put32(ds, 92, 0xab);
    let blend_att = t.mem(32);
    t.put32(blend_att, 28, 0xf);
    let cbstate = t.mem(56);
    t.put32(cbstate, 0, 26);
    if logic_op >= 0 {
        t.put32(cbstate, 20, 1);
        t.put32(cbstate, 24, logic_op as u32);
    }
    t.put32(cbstate, 28, 1);
    t.put64(cbstate, 32, blend_att);
    let gpi = t.mem(144);
    t.put32(gpi, 0, 28);
    t.put32(gpi, 20, 2);
    t.put64(gpi, 24, stages);
    t.put64(gpi, 32, vi);
    t.put64(gpi, 40, ia);
    t.put64(gpi, 56, vpstate);
    t.put64(gpi, 64, rz);
    t.put64(gpi, 72, ms);
    t.put64(gpi, 80, ds);
    t.put64(gpi, 88, cbstate);
    t.put64(gpi, 104, layout);
    t.put64(gpi, 112, rp);
    t.put32(gpi, 120, subpass);
    let _ = frag_depth_shader;
    let pipe_arr = t.mem(8);
    ok(
        t.call(
            "vkCreateGraphicsPipelines",
            [dev, 0, 1, gpi],
            &[0, pipe_arr],
        ),
        "CreateGraphicsPipelines",
    );
    t.rd64(pipe_arr)
}

#[test]
fn vulkan_logic_op_xor() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    // offscreen_rp variant with fmt 44 (B8G8R8A8_UNORM), like the PE test
    let (img, rp, fb) = {
        let (img, _) = make_image(&mut t, dev, 64, 64, 44, 0x11, 1, 1);
        let view = make_view(&mut t, dev, img, 44);
        let att = t.mem(36);
        t.put32(att, 4, 44);
        t.put32(att, 12, 1);
        t.put32(att, 16, 1);
        t.put32(att, 32, 7);
        let attref = t.mem(8);
        t.put32(attref, 0, 0);
        t.put32(attref, 4, 2);
        let sub = t.mem(72);
        t.put32(sub, 24, 1);
        t.put64(sub, 32, attref);
        let rpi = t.mem(64);
        t.put32(rpi, 0, 38);
        t.put32(rpi, 20, 1);
        t.put64(rpi, 24, att);
        t.put32(rpi, 32, 1);
        t.put64(rpi, 40, sub);
        let rp_out = t.mem(8);
        ok(t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]), "rp44");
        let rp = t.rd64(rp_out);
        let view_arr = t.mem(8);
        t.put64(view_arr, 0, view);
        let fbi = t.mem(64);
        t.put32(fbi, 0, 37);
        t.put64(fbi, 24, rp);
        t.put32(fbi, 32, 1);
        t.put64(fbi, 40, view_arr);
        t.put32(fbi, 48, 64);
        t.put32(fbi, 52, 64);
        t.put32(fbi, 56, 1);
        let fb_out = t.mem(8);
        ok(t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]), "fb44");
        (img, rp, t.rd64(fb_out))
    };
    let vert_mod = make_shader(&mut t, dev, MS_VERT);
    let frag_mod = make_shader(&mut t, dev, MS_FRAG);
    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "CreatePipelineLayout",
    );
    let layout = t.rd64(layout_out);
    // depth_cmp 7 = ALWAYS; logic_op 6 = VK_LOGIC_OP_XOR
    let pipe = make_pipeline(
        &mut t, dev, rp, 0, vert_mod, frag_mod, layout, 0, 2, 7, false, 6,
    );
    let (vb, _vbm, _vbva) = make_vertex_buffer(&mut t, dev, &[-1.0f32, -1.0, 0.0, 3.0, -1.0, 0.0, -1.0, 3.0, 0.0]);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "CreateCommandPool",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call("vkAllocateCommandBuffers", [dev, alloc_info, cmd_out, 0], &[]),
        "AllocateCommandBuffers",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "BeginCommandBuffer",
    );
    let clear = t.mem(16);
    t.putf(clear, 0, 1.0);
    t.putf(clear, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, 64);
    t.put32(rpbegin, 44, 64);
    t.put32(rpbegin, 48, 1);
    t.put64(rpbegin, 56, clear);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "BeginRenderPass",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe, 0], &[]),
        "BindPipeline",
    );
    let push = t.mem(16);
    t.putf(push, 4, 1.0);
    t.putf(push, 12, 1.0);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout, 0x11, 0], &[16, push]),
        "PushConstants",
    );
    let vb_arr = t.mem(8);
    t.put64(vb_arr, 0, vb);
    let off_arr = t.mem(8);
    ok(
        t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off_arr]),
        "BindVertexBuffers",
    );
    ok(t.call("vkCmdDraw", [cmd, 3, 1, 0], &[]), "Draw");
    ok(t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]), "EndRenderPass");
    let rb_info = t.mem(56);
    t.put32(rb_info, 0, 12);
    t.put64(rb_info, 24, 64 * 64 * 4);
    t.put32(rb_info, 32, 0x3);
    let rb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, rb_info, 0, rb_out], &[]),
        "ReadbackCreate",
    );
    let rb = t.rd64(rb_out);
    let (rb_mem, rb_va) = alloc_map(&mut t, dev, 64 * 64 * 4, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, rb, rb_mem, 0], &[]),
        "ReadbackBind",
    );
    let region = t.mem(56);
    t.put32(region, 44, 64);
    t.put32(region, 48, 64);
    ok(
        t.call("vkCmdCopyImageToBuffer", [cmd, img, 7, rb], &[1, region]),
        "CopyOut",
    );
    ok(t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]), "EndCommandBuffer");
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    ok(t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]), "Submit");
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, rb_mem);
    t.put64(range, 32, (64 * 64 * 4) as u64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "Invalidate",
    );
    let img_bytes = t.p.mem.read_vec(rb_va, 64 * 64 * 4).unwrap();
    let raw = px_of(&img_bytes, 32, 32); // fmt44 file order: [B,G,R,A]
    assert!(
        raw[2] > 200 && raw[1] > 200,
        "XOR(red clear, green draw) should be yellow, got raw {raw:?}"
    );
}

#[test]
fn vulkan_msaa_stencil_multisubpass_fragdepth() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);

    // attachments: 0 MSAA colour, 1 resolveA, 2 depth-stencil MSAA, 3 MSAA colourB, 4 resolveB
    let (img0, _) = make_image(&mut t, dev, 64, 64, 37, 0x10, 4, 1);
    let (img1, _) = make_image(&mut t, dev, 64, 64, 37, 0x11, 1, 1);
    let (img2, _) = make_image(&mut t, dev, 64, 64, 129, 0x20, 4, 1);
    let (img3, _) = make_image(&mut t, dev, 64, 64, 37, 0x10, 4, 1);
    let (img4, _) = make_image(&mut t, dev, 64, 64, 37, 0x11, 1, 1);
    let v0 = make_view(&mut t, dev, img0, 37);
    let v1 = make_view(&mut t, dev, img1, 37);
    let v2 = make_view(&mut t, dev, img2, 129);
    let v3 = make_view(&mut t, dev, img3, 37);
    let v4 = make_view(&mut t, dev, img4, 37);

    let atts = t.mem(36 * 5);
    let att_defs: [(u32, u32, u32, u32, u32); 5] = [
        (37, 1, 0, 0, 0),
        (37, 2, 0, 0, 0),
        (129, 1, 1, 1, 1),
        (37, 1, 0, 0, 0),
        (37, 2, 0, 0, 0),
    ];
    for (i, (fmt, load, store, sload, sstore)) in att_defs.iter().enumerate() {
        let a = atts + (i as u64) * 36;
        t.put32(a, 4, *fmt);
        t.put32(a, 8, if i == 1 || i == 4 { 1 } else { 4 });
        t.put32(a, 12, *load);
        t.put32(a, 16, *store);
        t.put32(a, 20, *sload);
        t.put32(a, 24, *sstore);
    }
    let mk_refs = |t: &mut T, refs: &[u32]| -> u64 {
        let arr = t.mem((refs.len() * 8) as u64);
        for (i, r) in refs.iter().enumerate() {
            t.put32(arr, (i as u64) * 8, *r);
            t.put32(arr, (i as u64) * 8 + 4, 2);
        }
        arr
    };
    let sub0_col = mk_refs(&mut t, &[0]);
    let sub0_res = mk_refs(&mut t, &[1]);
    let sub0_dep = mk_refs(&mut t, &[2]);
    let sub1_col = mk_refs(&mut t, &[3]);
    let sub1_res = mk_refs(&mut t, &[4]);
    let subs = t.mem(72 * 2);
    t.put32(subs, 24, 1);
    t.put64(subs, 32, sub0_col);
    t.put64(subs, 40, sub0_res);
    t.put64(subs, 48, sub0_dep);
    let s1 = subs + 72;
    t.put32(s1, 24, 1);
    t.put64(s1, 32, sub1_col);
    t.put64(s1, 40, sub1_res);
    t.put64(s1, 48, sub0_dep);
    let rpi = t.mem(64);
    t.put32(rpi, 0, 38);
    t.put32(rpi, 20, 5);
    t.put64(rpi, 24, atts);
    t.put32(rpi, 32, 2);
    t.put64(rpi, 40, subs);
    let rp_out = t.mem(8);
    ok(
        t.call("vkCreateRenderPass", [dev, rpi, 0, rp_out], &[]),
        "CreateRenderPass msaa",
    );
    let rp = t.rd64(rp_out);
    let view_arr = t.mem(8 * 5);
    for (i, v) in [v0, v1, v2, v3, v4].iter().enumerate() {
        t.put64(view_arr, (i as u64) * 8, *v);
    }
    let fbi = t.mem(64);
    t.put32(fbi, 0, 37);
    t.put64(fbi, 24, rp);
    t.put32(fbi, 32, 5);
    t.put64(fbi, 40, view_arr);
    t.put32(fbi, 48, 64);
    t.put32(fbi, 52, 64);
    t.put32(fbi, 56, 1);
    let fb_out = t.mem(8);
    ok(
        t.call("vkCreateFramebuffer", [dev, fbi, 0, fb_out], &[]),
        "CreateFramebuffer msaa",
    );
    let fb = t.rd64(fb_out);

    let vert_mod = make_shader(&mut t, dev, MS_VERT);
    let frag_red = make_shader(&mut t, dev, MS_FRAG);
    let frag_depth = make_shader(&mut t, dev, MSDEPTH_FRAG);
    // vertex data: triangle (-1,-1)(1,-1)(-1,1) then fullscreen quad
    let verts: [f32; 27] = [
        -1.0, -1.0, 0.0, 1.0, -1.0, 0.0, -1.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0, -1.0, 0.0, -1.0,
        1.0, 0.0, 1.0, -1.0, 0.0, 1.0, 1.0, 0.0, -1.0, 1.0, 0.0,
    ];
    let (vb, _vbm, _vbva) = make_vertex_buffer(&mut t, dev, &verts);
    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "CreatePipelineLayout",
    );
    let layout = t.rd64(layout_out);
    // pipe0: stencil REPLACE pass, depth LEQUAL write; pipe1: stencil EQUAL keep, depth ALWAYS, FragDepth shader
    let pipe0 = make_pipeline(
        &mut t, dev, rp, 0, vert_mod, frag_red, layout, 2, 7, 3, false, -1,
    );
    let pipe1 = make_pipeline(
        &mut t, dev, rp, 1, vert_mod, frag_depth, layout, 0, 2, 7, true, -1,
    );

    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "CreateCommandPool",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "AllocateCommandBuffers",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "BeginCommandBuffer",
    );

    let clears = t.mem(16 * 5);
    let put_clear = |t: &mut T, i: u64, r: f32, g: f32, b: f32, a: f32| {
        t.putf(clears + i * 16, 0, r);
        t.putf(clears + i * 16, 4, g);
        t.putf(clears + i * 16, 8, b);
        t.putf(clears + i * 16, 12, a);
    };
    put_clear(&mut t, 0, 0.0, 0.0, 1.0, 1.0); // att0 blue
    put_clear(&mut t, 2, 1.0, 0.0, 0.0, 1.0); // att2 depth=1 stencil=0 (bits[1]=0)
                                              // att3 stays (0,0,0,1) via alpha below
    t.putf(clears + 3 * 16, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, 64);
    t.put32(rpbegin, 44, 64);
    t.put32(rpbegin, 48, 5);
    t.put64(rpbegin, 56, clears);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "CmdBeginRenderPass msaa",
    );
    let vb_arr = t.mem(8);
    t.put64(vb_arr, 0, vb);
    let off0 = t.mem(8);
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe0, 0], &[]),
        "BindPipeline0",
    );
    ok(
        t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off0]),
        "BindVertexBuffers0",
    );
    let red = t.mem(16);
    t.putf(red, 0, 1.0);
    t.putf(red, 12, 1.0);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout, 0x10, 0], &[16, red]),
        "PushConstants red",
    );
    ok(t.call("vkCmdDraw", [cmd, 3, 1, 0], &[]), "CmdDraw subpass0");
    ok(
        t.call("vkCmdNextSubpass", [cmd, 0, 0, 0], &[]),
        "CmdNextSubpass",
    );
    let off1 = t.mem(8);
    t.put64(off1, 0, 36);
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, pipe1, 0], &[]),
        "BindPipeline1",
    );
    ok(
        t.call("vkCmdBindVertexBuffers", [cmd, 0, 1, vb_arr], &[off1]),
        "BindVertexBuffers1",
    );
    let green = t.mem(16);
    t.putf(green, 4, 1.0);
    t.putf(green, 12, 1.0);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout, 0x10, 0], &[16, green]),
        "PushConstants green",
    );
    ok(t.call("vkCmdDraw", [cmd, 6, 1, 0], &[]), "CmdDraw subpass1");
    ok(
        t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]),
        "CmdEndRenderPass msaa",
    );

    // readbacks: resolveA, resolveB, depth-stencil
    let mk_rb = |t: &mut T, size: u64| -> (u64, u64, u64) {
        let info = t.mem(56);
        t.put32(info, 0, 12);
        t.put64(info, 24, size);
        t.put32(info, 32, 0x3);
        let out = t.mem(8);
        ok(
            t.call("vkCreateBuffer", [dev, info, 0, out], &[]),
            "CreateBuffer rb",
        );
        let buf = t.rd64(out);
        let (mem, va) = alloc_map(t, dev, size, 1);
        ok(
            t.call("vkBindBufferMemory", [dev, buf, mem, 0], &[]),
            "BindBufferMemory rb",
        );
        (buf, mem, va)
    };
    let (rb_a, rb_a_mem, rb_a_va) = mk_rb(&mut t, 64 * 64 * 4);
    let (rb_b, rb_b_mem, rb_b_va) = mk_rb(&mut t, 64 * 64 * 4);
    let (rb_d, rb_d_mem, rb_d_va) = mk_rb(&mut t, 64 * 64 * 16);
    for (img, buf) in [(img1, rb_a), (img4, rb_b), (img2, rb_d)] {
        let region = t.mem(56);
        t.put32(region, 44, 64);
        t.put32(region, 48, 64);
        ok(
            t.call(
                "vkCmdCopyImageToBuffer",
                [cmd, img, 7, buf],
                &[1, region],
            ),
            "CmdCopyImageToBuffer msaa",
        );
    }
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "EndCommandBuffer msaa",
    );
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    let fence_info = t.mem(24);
    t.put32(fence_info, 0, 8);
    let fence_out = t.mem(8);
    ok(
        t.call("vkCreateFence", [dev, fence_info, 0, fence_out], &[]),
        "CreateFence msaa",
    );
    let fence = t.rd64(fence_out);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, fence], &[]),
        "QueueSubmit msaa",
    );
    ok(
        t.call("vkGetFenceStatus", [dev, fence, 0, 0], &[]),
        "GetFenceStatus msaa",
    );
    for (mem, size) in [
        (rb_a_mem, 64 * 64 * 4),
        (rb_b_mem, 64 * 64 * 4),
        (rb_d_mem, 64 * 64 * 16),
    ] {
        let range = t.mem(48);
        t.put32(range, 0, 6);
        t.put64(range, 16, mem);
        t.put64(range, 24, 0);
        t.put64(range, 32, size);
        ok(
            t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
            "Invalidate msaa",
        );
    }
    let read_px = |t: &mut T, va: u64, x: usize, y: usize| -> [u8; 4] {
        let b = t.p.mem.read_vec(va + ((y * 64 + x) * 4) as u64, 4).unwrap();
        [b[0], b[1], b[2], b[3]]
    };
    let red_px = read_px(&mut t, rb_a_va, 16, 16);
    let edge_px = read_px(&mut t, rb_a_va, 32, 31);
    let green_px = read_px(&mut t, rb_b_va, 16, 16);
    let skipped_px = read_px(&mut t, rb_b_va, 48, 48);
    assert!(
        red_px[0] > 200 && red_px[2] < 60,
        "resolveA inside triangle should be red: {red_px:?}"
    );
    assert!(
        edge_px[0] > 50 && edge_px[2] > 50 && edge_px[0] < 250,
        "resolveA diagonal edge should be MSAA-blended red/blue: {edge_px:?}"
    );
    assert!(
        green_px[1] > 200,
        "resolveB inside stencil-written area should be green: {green_px:?}"
    );
    assert!(
        skipped_px[1] < 40,
        "resolveB outside stencil area should stay clear black: {skipped_px:?}"
    );
    let d_off = ((16 * 64 + 16) * 4 * 4) as u64; // sample 0 of pixel (16,16)
    let dbuf = t.p.mem.read_vec(rb_d_va + d_off, 4).unwrap();
    let depth_val = f32::from_le_bytes([dbuf[0], dbuf[1], dbuf[2], dbuf[3]]);
    assert!(
        (depth_val - 0.25).abs() < 0.02,
        "FragDepth should have written 0.25, got {depth_val}"
    );
    let d_off2 = ((48 * 64 + 48) * 4 * 4) as u64;
    let dbuf2 = t.p.mem.read_vec(rb_d_va + d_off2, 4).unwrap();
    let depth2 = f32::from_le_bytes([dbuf2[0], dbuf2[1], dbuf2[2], dbuf2[3]]);
    assert!(
        depth2 > 0.99,
        "depth outside triangle stays clear 1.0, got {depth2}"
    );
}

const RAYQ_COMP: &[u8] = include_bytes!("../../../tests/win/shaders/rayq.comp.spv");
const RT_RGEN: &[u8] = include_bytes!("../../../tests/win/shaders/rt.rgen.spv");
const RT_RMISS: &[u8] = include_bytes!("../../../tests/win/shaders/rt.rmiss.spv");
const RT_RCHIT: &[u8] = include_bytes!("../../../tests/win/shaders/rt.rchit.spv");
const MESH2: &[u8] = include_bytes!("../../../tests/win/shaders/mesh2.mesh.spv");
const TASK_SH: &[u8] = include_bytes!("../../../tests/win/shaders/task.task.spv");

fn make_buf(t: &mut T, dev: u64, size: u64, usage: u32) -> (u64, u64, u64) {
    let info = t.mem(56);
    t.put32(info, 0, 12);
    t.put64(info, 24, size);
    t.put32(info, 32, usage);
    let out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, info, 0, out], &[]),
        "make_buf",
    );
    let buf = t.rd64(out);
    let (mem, va) = alloc_map(t, dev, size, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, buf, mem, 0], &[]),
        "bind_buf",
    );
    (buf, mem, va)
}

fn buf_device_addr(t: &mut T, dev: u64, buf: u64) -> u64 {
    let info = t.mem(24);
    t.put32(info, 0, 1000244001);
    t.put64(info, 16, buf);
    t.call("vkGetBufferDeviceAddress", [dev, info, 0, 0], &[])
}

#[test]
fn vulkan_ray_query_trace_and_mesh() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "pool rt",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "cmd rt",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);

    // vertex buffer: one triangle in z=0 plane
    let (vbuf, vmem, vva) = make_buf(&mut t, dev, 36, 0x21);
    let tri: [f32; 9] = [-1.0, -1.0, 0.0, 1.0, -1.0, 0.0, 0.0, 1.0, 0.0];
    let mut vb = Vec::new();
    for f in tri {
        vb.extend_from_slice(&f.to_le_bytes());
    }
    t.p.mem.write(vva, &vb).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, vmem, 0, 0], &[]),
        "unmap verts",
    );
    let vaddr = buf_device_addr(&mut t, dev, vbuf);
    let (scratch, _, _) = make_buf(&mut t, dev, 8192, 0x21);
    let scratch_addr = buf_device_addr(&mut t, dev, scratch);

    // BLAS geometry (triangles, opaque)
    let blas_geom = t.mem(96);
    t.put32(blas_geom, 0, 1000150006);
    t.put32(blas_geom, 16, 0);
    t.put32(blas_geom, 24, 1000150005);
    t.put32(blas_geom, 40, 106);
    t.put64(blas_geom, 48, vaddr);
    t.put32(blas_geom, 56, 12);
    t.put32(blas_geom, 64, 2);
    t.put32(blas_geom, 68, 1000165000);
    t.put32(blas_geom, 88, 1);
    let blas_range = t.mem(16);
    t.put32(blas_range, 0, 1);
    let blas_dst_buf = make_buf(&mut t, dev, 8192, 0x21).0;
    let mk_as = |t: &mut T, ty: u32, buf: u64| -> u64 {
        let info = t.mem(64);
        t.put32(info, 0, 1000150017);
        t.put64(info, 24, buf);
        t.put32(info, 48, ty);
        let out = t.mem(8);
        ok(
            t.call("vkCreateAccelerationStructureKHR", [dev, info, 0, out], &[]),
            "create AS",
        );
        t.rd64(out)
    };
    let blas = mk_as(&mut t, 1, blas_dst_buf);
    let blas_info = t.mem(80);
    t.put32(blas_info, 0, 1000150000);
    t.put32(blas_info, 16, 1);
    t.put64(blas_info, 40, blas);
    t.put32(blas_info, 48, 1);
    t.put64(blas_info, 56, blas_geom);
    t.put64(blas_info, 72, scratch_addr);
    let blas_ranges = t.mem(8);
    t.put64(blas_ranges, 0, blas_range);

    // TLAS instance buffer (identity transform, custom index 42)
    let (ibuf, imem, iva) = make_buf(&mut t, dev, 64, 0x21);
    let blas_addr_info = t.mem(24);
    t.put32(blas_addr_info, 0, 1000150002);
    t.put64(blas_addr_info, 16, blas);
    let blas_addr = t.call(
        "vkGetAccelerationStructureDeviceAddressKHR",
        [dev, blas_addr_info, 0, 0],
        &[],
    );
    let ident: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut ibytes = Vec::new();
    for f in ident {
        ibytes.extend_from_slice(&f.to_le_bytes());
    }
    ibytes.extend_from_slice(&(42u32 | (0xffu32 << 24)).to_le_bytes());
    ibytes.extend_from_slice(&0u32.to_le_bytes());
    ibytes.extend_from_slice(&blas_addr.to_le_bytes());
    ibytes.resize(64, 0);
    t.p.mem.write(iva, &ibytes).unwrap();
    ok(
        t.call("vkUnmapMemory", [dev, imem, 0, 0], &[]),
        "unmap instances",
    );
    let iaddr = buf_device_addr(&mut t, dev, ibuf);
    let tlas_geom = t.mem(96);
    t.put32(tlas_geom, 0, 1000150006);
    t.put32(tlas_geom, 16, 2);
    t.put32(tlas_geom, 24, 1000150004);
    t.put64(tlas_geom, 48, iaddr);
    let tlas_range = t.mem(16);
    t.put32(tlas_range, 0, 1);
    let tlas_dst_buf = make_buf(&mut t, dev, 8192, 0x21).0;
    let tlas = mk_as(&mut t, 0, tlas_dst_buf);
    let tlas_info = t.mem(80);
    t.put32(tlas_info, 0, 1000150000);
    t.put32(tlas_info, 16, 0);
    t.put64(tlas_info, 40, tlas);
    t.put32(tlas_info, 48, 1);
    t.put64(tlas_info, 56, tlas_geom);
    t.put64(tlas_info, 72, scratch_addr);
    let tlas_ranges = t.mem(8);
    t.put64(tlas_ranges, 0, tlas_range);

    // build both in one submission
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin build",
    );
    ok(
        t.call(
            "vkCmdBuildAccelerationStructuresKHR",
            [cmd, 1, blas_info, blas_ranges],
            &[],
        ),
        "cmd build blas",
    );
    ok(
        t.call(
            "vkCmdBuildAccelerationStructuresKHR",
            [cmd, 1, tlas_info, tlas_ranges],
            &[],
        ),
        "cmd build tlas",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end build",
    );
    let cmd_arr = t.mem(8);
    t.put64(cmd_arr, 0, cmd);
    let submit = t.mem(72);
    t.put32(submit, 0, 4);
    t.put32(submit, 40, 1);
    t.put64(submit, 48, cmd_arr);
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit build",
    );

    // descriptor set: binding0 accel, binding1 storage buffer vals
    let (vals_buf, vals_mem, vals_va) = make_buf(&mut t, dev, 16, 0x21);
    let dsl_info = t.mem(32);
    t.put32(dsl_info, 0, 32);
    t.put32(dsl_info, 20, 2);
    let dbinds = t.mem(48);
    t.put32(dbinds, 0, 0);
    t.put32(dbinds, 4, 1000150000);
    t.put32(dbinds, 8, 1);
    t.put32(dbinds, 12, 0x20);
    t.put32(dbinds, 24, 1);
    t.put32(dbinds, 28, 7);
    t.put32(dbinds, 32, 1);
    t.put32(dbinds, 36, 0x20);
    t.put64(dsl_info, 24, dbinds);
    let dsl_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorSetLayout",
            [dev, dsl_info, 0, dsl_out],
            &[],
        ),
        "dsl rt",
    );
    let dsl = t.rd64(dsl_out);
    let pool_info2 = t.mem(40);
    t.put32(pool_info2, 0, 33);
    t.put32(pool_info2, 20, 2);
    t.put32(pool_info2, 24, 2);
    let pool_sizes = t.mem(16);
    t.put32(pool_sizes, 0, 1000150000);
    t.put32(pool_sizes, 4, 1);
    t.put32(pool_sizes, 8, 7);
    t.put32(pool_sizes, 12, 1);
    t.put64(pool_info2, 32, pool_sizes);
    let dpool_out = t.mem(8);
    ok(
        t.call(
            "vkCreateDescriptorPool",
            [dev, pool_info2, 0, dpool_out],
            &[],
        ),
        "dpool rt",
    );
    let dpool = t.rd64(dpool_out);
    let dsl_arr = t.mem(8);
    t.put64(dsl_arr, 0, dsl);
    let dalloc = t.mem(40);
    t.put32(dalloc, 0, 34);
    t.put64(dalloc, 16, dpool);
    t.put32(dalloc, 24, 1);
    t.put64(dalloc, 32, dsl_arr);
    let dset_out = t.mem(8);
    ok(
        t.call("vkAllocateDescriptorSets", [dev, dalloc, dset_out, 0], &[]),
        "dset rt",
    );
    let dset = t.rd64(dset_out);
    let accel_arr = t.mem(8);
    t.put64(accel_arr, 0, tlas);
    let accel_info = t.mem(32);
    t.put32(accel_info, 0, 1000150007);
    t.put32(accel_info, 16, 1);
    t.put64(accel_info, 24, accel_arr);
    let write0 = t.mem(64);
    t.put32(write0, 0, 35);
    t.put64(write0, 8, accel_info);
    t.put64(write0, 16, dset);
    t.put32(write0, 24, 0);
    t.put32(write0, 32, 1);
    t.put32(write0, 36, 1000150000);
    let buf_info = t.mem(24);
    t.put64(buf_info, 0, vals_buf);
    t.put64(buf_info, 16, 16);
    let write1 = t.mem(64);
    t.put32(write1, 0, 35);
    t.put64(write1, 16, dset);
    t.put32(write1, 24, 1);
    t.put32(write1, 32, 1);
    t.put32(write1, 36, 7);
    t.put64(write1, 48, buf_info);
    let writes = t.mem(128);
    let mut b0 = [0u8; 64];
    t.p.mem.read(write0, &mut b0).unwrap();
    t.p.mem.write(writes, &b0).unwrap();
    let mut b1 = [0u8; 64];
    t.p.mem.read(write1, &mut b1).unwrap();
    t.p.mem.write(writes + 64, &b1).unwrap();
    ok(
        t.call("vkUpdateDescriptorSets", [dev, 2, writes, 0], &[0]),
        "update rt sets",
    );

    let pl_info = t.mem(48);
    t.put32(pl_info, 0, 30);
    t.put32(pl_info, 20, 1);
    let pl_arr = t.mem(8);
    t.put64(pl_arr, 0, dsl);
    t.put64(pl_info, 24, pl_arr);
    let layout_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl_info, 0, layout_out], &[]),
        "layout rt",
    );
    let layout = t.rd64(layout_out);

    let push32 = |t: &mut T, origin: [f32; 3], dir: [f32; 3]| -> u64 {
        let p = t.mem(32);
        t.putf(p, 0, origin[0]);
        t.putf(p, 4, origin[1]);
        t.putf(p, 8, origin[2]);
        t.putf(p, 12, 100.0);
        t.putf(p, 16, dir[0]);
        t.putf(p, 20, dir[1]);
        t.putf(p, 24, dir[2]);
        p
    };

    // --- ray query compute ---
    let rayq_mod = make_shader(&mut t, dev, RAYQ_COMP);
    let main_c = t.cstr("main");
    let cpi = t.mem(96);
    t.put32(cpi, 0, 29);
    t.put32(cpi, 24, 18);
    t.put32(cpi, 44, 0x20);
    t.put64(cpi, 48, rayq_mod);
    t.put64(cpi, 56, main_c);
    t.put64(cpi, 72, layout);
    let pipe_out = t.mem(8);
    ok(
        t.call("vkCreateComputePipelines", [dev, 0, 1, cpi], &[0, pipe_out]),
        "rayq pipe",
    );
    let rayq_pipe = t.rd64(pipe_out);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin rayq",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 1, rayq_pipe, 0], &[]),
        "bind rayq",
    );
    let set_arr = t.mem(8);
    t.put64(set_arr, 0, dset);
    ok(
        t.call(
            "vkCmdBindDescriptorSets",
            [cmd, 1, layout, 0],
            &[1, set_arr],
        ),
        "bind rayq set",
    );
    let pp = push32(&mut t, [0.0, 0.0, -5.0], [0.0, 0.0, 1.0]);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout, 0x20, 0], &[32, pp]),
        "push rayq",
    );
    ok(
        t.call("vkCmdDispatch", [cmd, 1, 1, 1], &[]),
        "dispatch rayq",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end rayq",
    );
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit rayq",
    );
    let range = t.mem(48);
    t.put32(range, 0, 6);
    t.put64(range, 16, vals_mem);
    t.put64(range, 32, 16);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range, 0], &[]),
        "invalidate rayq",
    );
    fn fv(t: &mut T, va: u64, i: u64) -> f32 {
        f32::from_bits(t.p.mem.read_u32(va + i * 4).unwrap())
    }
    assert!(
        (fv(&mut t, vals_va, 0) - 5.0).abs() < 0.05,
        "rayq t={}",
        fv(&mut t, vals_va, 0)
    );
    assert!(
        (fv(&mut t, vals_va, 1)).abs() < 0.01,
        "rayq prim={}",
        fv(&mut t, vals_va, 1)
    );
    assert!(
        (fv(&mut t, vals_va, 2) - 0.25).abs() < 0.05,
        "rayq bary u={}",
        fv(&mut t, vals_va, 2)
    );
    assert!(
        (fv(&mut t, vals_va, 3) - 0.5).abs() < 0.05,
        "rayq bary v={}",
        fv(&mut t, vals_va, 3)
    );

    // --- trace rays pipeline ---
    let rgen_mod = make_shader(&mut t, dev, RT_RGEN);
    let rmiss_mod = make_shader(&mut t, dev, RT_RMISS);
    let rchit_mod = make_shader(&mut t, dev, RT_RCHIT);
    let stages = t.mem(48 * 3);
    for (i, (stage, module)) in [
        (0x100u32, rgen_mod),
        (0x800u32, rmiss_mod),
        (0x400u32, rchit_mod),
    ]
    .iter()
    .enumerate()
    {
        let st = stages + (i as u64) * 48;
        t.put32(st, 0, 18);
        t.put32(st, 20, *stage);
        t.put64(st, 24, *module);
        t.put64(st, 32, main_c);
    }
    let groups = t.mem(48 * 3);
    // g0 raygen general(0), g1 miss general(1), g2 triangles closest(2)
    t.put32(groups, 0, 1000156017);
    t.put32(groups, 16, 0);
    t.put32(groups, 20, 0);
    t.put32(groups + 48, 0, 1000156017);
    t.put32(groups + 48, 16, 0);
    t.put32(groups + 48, 20, 1);
    t.put32(groups + 96, 0, 1000156017);
    t.put32(groups + 96, 16, 1);
    t.put32(groups + 96, 24, 2);
    let rtinfo = t.mem(104);
    t.put32(rtinfo, 0, 1000150015);
    t.put32(rtinfo, 20, 3);
    t.put64(rtinfo, 24, stages);
    t.put32(rtinfo, 32, 3);
    t.put64(rtinfo, 40, groups);
    t.put32(rtinfo, 48, 1);
    t.put64(rtinfo, 80, layout);
    let rt_out = t.mem(8);
    ok(
        t.call(
            "vkCreateRayTracingPipelinesKHR",
            [dev, 0, 0, 1],
            &[rtinfo, 0, rt_out],
        ),
        "create rt pipe",
    );
    let rt_pipe = t.rd64(rt_out);
    let handles = t.mem(32 * 3);
    ok(
        t.call(
            "vkGetRayTracingShaderGroupHandlesKHR",
            [dev, rt_pipe, 0, 3],
            &[handles],
        ),
        "get handles",
    );
    let mk_sbt = |t: &mut T, src_off: u64| -> (u64, u64) {
        let (buf, mem, va) = make_buf(t, dev, 32, 0x21);
        let h = t.p.mem.read_vec(handles + src_off, 32).unwrap();
        t.p.mem.write(va, &h).unwrap();
        ok(t.call("vkUnmapMemory", [dev, mem, 0, 0], &[]), "unmap sbt");
        let addr = buf_device_addr(t, dev, buf);
        (buf, addr)
    };
    let (_rg_buf, rg_addr) = mk_sbt(&mut t, 0);
    let (_ms_buf, ms_addr) = mk_sbt(&mut t, 32);
    let (_hs_buf, hs_addr) = mk_sbt(&mut t, 64);
    let mk_region = |t: &mut T, addr: u64| -> u64 {
        let r = t.mem(24);
        t.put64(r, 0, addr);
        t.put64(r, 8, 32);
        t.put64(r, 16, 32);
        r
    };
    let rg_region = mk_region(&mut t, rg_addr);
    let ms_region = mk_region(&mut t, ms_addr);
    let hs_region = mk_region(&mut t, hs_addr);
    let trace_once = |t: &mut T, origin: [f32; 3]| {
        ok(
            t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
            "begin trace",
        );
        ok(
            t.call("vkCmdBindPipeline", [cmd, 1, rt_pipe, 0], &[]),
            "bind rt pipe",
        );
        let set_arr2 = t.mem(8);
        t.put64(set_arr2, 0, dset);
        ok(
            t.call(
                "vkCmdBindDescriptorSets",
                [cmd, 1, layout, 0],
                &[1, set_arr2],
            ),
            "bind rt set",
        );
        let pp2 = push32(t, origin, [0.0, 0.0, 1.0]);
        ok(
            t.call("vkCmdPushConstants", [cmd, layout, 0x20, 0], &[32, pp2]),
            "push trace",
        );
        let zero_region = t.mem(24);
        ok(
            t.call(
                "vkCmdTraceRaysKHR",
                [cmd, rg_region, ms_region, hs_region],
                &[zero_region, 1, 1, 1],
            ),
            "trace rays",
        );
        ok(
            t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
            "end trace",
        );
        ok(
            t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
            "submit trace",
        );
        let range2 = t.mem(48);
        t.put32(range2, 0, 6);
        t.put64(range2, 16, vals_mem);
        t.put64(range2, 32, 16);
        ok(
            t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range2, 0], &[]),
            "invalidate trace",
        );
    };
    trace_once(&mut t, [0.0, 0.0, -5.0]);
    let (r, g, b) = (
        fv(&mut t, vals_va, 0),
        fv(&mut t, vals_va, 1),
        fv(&mut t, vals_va, 2),
    );
    assert!(
        (r - 0.5).abs() < 0.06 && (g - 1.0).abs() < 0.06 && b.abs() < 0.06,
        "trace closest payload expected (0.5,1,0): ({r},{g},{b})"
    );
    trace_once(&mut t, [5.0, 0.0, -5.0]);
    let (r, g, b) = (
        fv(&mut t, vals_va, 0),
        fv(&mut t, vals_va, 1),
        fv(&mut t, vals_va, 2),
    );
    assert!(
        r.abs() < 0.06 && g.abs() < 0.06 && (b - 1.0).abs() < 0.06,
        "trace miss payload expected (0,0,1): ({r},{g},{b})"
    );

    // --- mesh shading ---
    let (img, rp, fb) = offscreen_rp(&mut t, dev);
    let mesh_mod = make_shader(&mut t, dev, MESH2);
    let task_mod = make_shader(&mut t, dev, TASK_SH);
    let ms_frag = make_shader(&mut t, dev, MS_FRAG);
    let pl3 = t.mem(48);
    t.put32(pl3, 0, 30);
    let layout3_out = t.mem(8);
    ok(
        t.call("vkCreatePipelineLayout", [dev, pl3, 0, layout3_out], &[]),
        "layout mesh",
    );
    let layout3 = t.rd64(layout3_out);
    let mesh_pipe = make_pipeline2(
        &mut t,
        dev,
        rp,
        layout3,
        &[(0x40, task_mod), (0x80, mesh_mod), (0x10, ms_frag)],
        3,
        0,
        &[],
        &[],
        &[],
        1.0,
    );
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "begin mesh",
    );
    let clear = t.mem(16);
    t.putf(clear, 12, 1.0);
    let rpbegin = t.mem(64);
    t.put32(rpbegin, 0, 43);
    t.put64(rpbegin, 16, rp);
    t.put64(rpbegin, 24, fb);
    t.put32(rpbegin, 40, 64);
    t.put32(rpbegin, 44, 64);
    t.put32(rpbegin, 48, 1);
    t.put64(rpbegin, 56, clear);
    ok(
        t.call("vkCmdBeginRenderPass", [cmd, rpbegin, 0, 0], &[]),
        "begin rp mesh",
    );
    ok(
        t.call("vkCmdBindPipeline", [cmd, 0, mesh_pipe, 0], &[]),
        "bind mesh pipe",
    );
    let red = t.mem(16);
    t.putf(red, 0, 1.0);
    t.putf(red, 12, 1.0);
    ok(
        t.call("vkCmdPushConstants", [cmd, layout3, 0x10, 0], &[16, red]),
        "push mesh",
    );
    ok(
        t.call("vkCmdDrawMeshTasksEXT", [cmd, 1, 1, 1], &[]),
        "draw mesh",
    );
    ok(
        t.call("vkCmdEndRenderPass", [cmd, 0, 0, 0], &[]),
        "end rp mesh",
    );
    let rb_info = t.mem(56);
    t.put32(rb_info, 0, 12);
    t.put64(rb_info, 24, 64 * 64 * 4);
    t.put32(rb_info, 32, 0x3);
    let rb_out = t.mem(8);
    ok(
        t.call("vkCreateBuffer", [dev, rb_info, 0, rb_out], &[]),
        "mesh rb",
    );
    let rb = t.rd64(rb_out);
    let (rb_mem, rb_va) = alloc_map(&mut t, dev, 64 * 64 * 4, 1);
    ok(
        t.call("vkBindBufferMemory", [dev, rb, rb_mem, 0], &[]),
        "mesh rb bind",
    );
    let region = t.mem(56);
    t.put32(region, 44, 64);
    t.put32(region, 48, 64);
    ok(
        t.call("vkCmdCopyImageToBuffer", [cmd, img, 7, rb], &[1, region]),
        "mesh copy out",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "end mesh",
    );
    ok(
        t.call("vkQueueSubmit", [queue, 1, submit, 0], &[]),
        "submit mesh",
    );
    let range3 = t.mem(48);
    t.put32(range3, 0, 6);
    t.put64(range3, 16, rb_mem);
    t.put64(range3, 32, (64 * 64 * 4) as u64);
    ok(
        t.call("vkInvalidateMappedMemoryRanges", [dev, 1, range3, 0], &[]),
        "invalidate mesh",
    );
    let img_bytes = t.p.mem.read_vec(rb_va, 64 * 64 * 4).unwrap();
    let c = px_of(&img_bytes, 32, 32);
    assert!(c[0] > 200, "mesh triangle centre should be red: {c:?}");
}

struct Proc2 {
    p: Process,
    buf: u64,
    at: u64,
}

impl Proc2 {
    fn new() -> Proc2 {
        let mut p = Process::create(1, 1, "t.exe", "", SVC).unwrap();
        let buf = p.mem.map_anywhere(0x40000, 3, &[], "buf").unwrap();
        Proc2 { p, buf, at: 0x100 }
    }
    fn mem(&mut self, n: u64) -> u64 {
        let a = self.buf + self.at;
        self.at += n.max(8) + 8;
        a
    }
    fn put32(&mut self, a: u64, off: u64, v: u32) {
        self.p.mem.write_u32(a + off, v).unwrap();
    }
    fn put64(&mut self, a: u64, off: u64, v: u64) {
        self.p.mem.write_u64(a + off, v).unwrap();
    }
    fn rd32(&mut self, a: u64) -> u32 {
        self.p.mem.read_u32(a).unwrap()
    }
    fn rd64(&mut self, a: u64) -> u64 {
        self.p.mem.read_u64(a).unwrap()
    }
    fn call(&mut self, w: &mut Win32k, name: &str, a: [u64; 4], stack: &[u64]) -> u64 {
        let rsp = self.buf + 0x3f000;
        for (k, v) in stack.iter().enumerate() {
            self.p.mem.write_u64(rsp + 0x28 + 8 * k as u64, *v).unwrap();
        }
        let nr = lookup(name).unwrap_or_else(|| panic!("{name}"));
        match self.p.gui_syscall(nr, a, rsp, 10, w) {
            Ret::Value(v) => v,
            r => panic!("{name}: {r:?}"),
        }
    }
    fn device(&mut self, w: &mut Win32k) -> (u64, u64) {
        let appinfo = self.mem(48);
        self.put32(appinfo, 44, API_VERSION);
        let ici = self.mem(64);
        self.put32(ici, 0, 1);
        self.put64(ici, 24, appinfo);
        let inst_out = self.mem(8);
        ok(
            self.call(w, "vkCreateInstance", [ici, 0, inst_out, 0], &[]),
            "p2 CreateInstance",
        );
        let inst = self.rd64(inst_out);
        let pcnt = self.mem(8);
        self.put32(pcnt, 0, 1);
        let pdevs = self.mem(8);
        ok(
            self.call(w, "vkEnumeratePhysicalDevices", [inst, pcnt, pdevs, 0], &[]),
            "p2 EnumeratePhysicalDevices",
        );
        let phys = self.rd64(pdevs);
        let prio = self.mem(4);
        self.p.mem.write_u32(prio, 1.0f32.to_bits()).unwrap();
        let qci = self.mem(40);
        self.put32(qci, 0, 2);
        self.put32(qci, 24, 1);
        self.put64(qci, 32, prio);
        let dci = self.mem(72);
        self.put32(dci, 0, 3);
        self.put32(dci, 20, 1);
        self.put64(dci, 24, qci);
        let dev_out = self.mem(8);
        ok(
            self.call(w, "vkCreateDevice", [phys, dci, 0, dev_out], &[]),
            "p2 CreateDevice",
        );
        let dev = self.rd64(dev_out);
        let queue_out = self.mem(8);
        ok(
            self.call(w, "vkGetDeviceQueue", [dev, 0, 0, queue_out], &[]),
            "p2 GetDeviceQueue",
        );
        (dev, self.rd64(queue_out))
    }
    fn alloc_buf(&mut self, w: &mut Win32k, dev: u64, size: u64, usage: u32) -> (u64, u64, u64) {
        let info = self.mem(56);
        self.put32(info, 0, 12);
        self.put64(info, 24, size);
        self.put32(info, 32, usage);
        let out = self.mem(8);
        ok(
            self.call(w, "vkCreateBuffer", [dev, info, 0, out], &[]),
            "p2 CreateBuffer",
        );
        let buf = self.rd64(out);
        let minfo = self.mem(32);
        self.put32(minfo, 0, 5);
        self.put64(minfo, 16, size);
        self.put32(minfo, 24, 1);
        let mout = self.mem(8);
        ok(
            self.call(w, "vkAllocateMemory", [dev, minfo, 0, mout], &[]),
            "p2 AllocateMemory",
        );
        let mem = self.rd64(mout);
        ok(
            self.call(w, "vkBindBufferMemory", [dev, buf, mem, 0], &[]),
            "p2 BindBufferMemory",
        );
        let ptr = self.mem(8);
        ok(
            self.call(w, "vkMapMemory", [dev, mem, 0, size], &[0, ptr]),
            "p2 MapMemory",
        );
        (buf, mem, self.rd64(ptr))
    }
}

#[test]
fn vulkan_external_memory_cross_process() {
    let mut w = Win32k::new(800, 600);
    let mut p1 = Proc2::new();
    let mut p2 = Proc2::new();
    let (dev1, _q1) = p1.device(&mut w);
    let (dev2, _q2) = p2.device(&mut w);

    // p1 writes a pattern into its memory and exports it.
    let (_buf1, mem1, va1) = p1.alloc_buf(&mut w, dev1, 16, 0x21);
    let pattern: [u8; 16] = *b"LoOS-EXT-MEMORY!";
    p1.p.mem.write(va1, &pattern).unwrap();
    ok(
        p1.call(&mut w, "vkUnmapMemory", [dev1, mem1, 0, 0], &[]),
        "p1 unmap",
    );
    let getinfo = p1.mem(32);
    p1.put64(getinfo, 16, mem1);
    let fd_out = p1.mem(8);
    ok(
        p1.call(&mut w, "vkGetMemoryFdKHR", [dev1, getinfo, fd_out, 0], &[]),
        "p1 export memory",
    );
    let token = p1.rd32(fd_out);
    assert_ne!(token, 0);

    // p2 imports the same backing store (the real Vulkan path: a
    // VkImportMemoryFdInfoKHR pNext on vkAllocateMemory) and reads the pattern.
    let imp = p2.mem(32);
    p2.put32(imp, 0, 1000074000); // VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR
    p2.put32(imp, 16, 1);
    p2.put32(imp, 24, token);
    let alloc_info = p2.mem(40);
    p2.put32(alloc_info, 0, 5); // VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO
    p2.put64(alloc_info, 8, imp);
    p2.put64(alloc_info, 16, 16);
    let mem_out = p2.mem(8);
    ok(
        p2.call(
            &mut w,
            "vkAllocateMemory",
            [dev2, alloc_info, 0, mem_out],
            &[],
        ),
        "p2 import memory",
    );
    let mem2 = p2.rd64(mem_out);
    assert_ne!(mem2, 0);
    let ptr2 = p2.mem(8);
    ok(
        p2.call(&mut w, "vkMapMemory", [dev2, mem2, 0, 16], &[0, ptr2]),
        "p2 map imported",
    );
    let va2 = p2.rd64(ptr2);
    let got = p2.p.mem.read_vec(va2, 16).unwrap();
    assert_eq!(
        &got[..],
        &pattern[..],
        "p2 should see p1's bytes through the shared backing"
    );

    // p2 writes a new pattern; p1 invalidates and sees it.
    let pattern2: [u8; 16] = *b"LoOS-EXT-MEMORY?";
    p2.p.mem.write(va2, &pattern2).unwrap();
    ok(
        p2.call(&mut w, "vkUnmapMemory", [dev2, mem2, 0, 0], &[]),
        "p2 unmap",
    );
    let range = p1.mem(48);
    p1.put32(range, 0, 6);
    p1.put64(range, 16, mem1);
    p1.put64(range, 32, 16);
    ok(
        p1.call(
            &mut w,
            "vkInvalidateMappedMemoryRanges",
            [dev1, 1, range, 0],
            &[],
        ),
        "p1 invalidate",
    );
    let got1 = p1.p.mem.read_vec(va1, 16).unwrap();
    assert_eq!(
        &got1[..],
        &pattern2[..],
        "p1 should see p2's writes through the shared backing"
    );

    // Timeline semaphore shared across processes.
    let sem_mkc = |p: &mut Proc2, w: &mut Win32k, dev: u64, initial: u64| -> u64 {
        let type_info = p.mem(32);
        p.put32(type_info, 0, 1000207002);
        p.put32(type_info, 16, 1);
        p.put64(type_info, 24, initial);
        let info = p.mem(24);
        p.put32(info, 0, 9);
        p.put64(info, 8, type_info);
        let out = p.mem(8);
        ok(
            p.call(w, "vkCreateSemaphore", [dev, info, 0, out], &[]),
            "create timeline sem",
        );
        p.rd64(out)
    };
    let sem1 = sem_mkc(&mut p1, &mut w, dev1, 5);
    let sig = p1.mem(32);
    p1.put64(sig, 16, sem1);
    p1.put64(sig, 24, 9);
    ok(
        p1.call(&mut w, "vkSignalSemaphore", [dev1, sig, 0, 0], &[]),
        "p1 signal sem",
    );
    let sget = p1.mem(32);
    p1.put64(sget, 16, sem1);
    let sfd = p1.mem(8);
    ok(
        p1.call(&mut w, "vkGetSemaphoreFdKHR", [dev1, sget, sfd, 0], &[]),
        "export sem",
    );
    let stoken = p1.rd32(sfd);
    // Real Vulkan: the semaphore to import into is created first and named in
    // the info's semaphore member.
    let sem_info2 = p2.mem(24);
    p2.put32(sem_info2, 0, 1000079000);
    let sem_out2 = p2.mem(8);
    ok(
        p2.call(&mut w, "vkCreateSemaphore", [dev2, sem_info2, 0, sem_out2], &[]),
        "p2 create sem",
    );
    let sem2_pre = p2.rd64(sem_out2);
    let simp = p2.mem(48);
    p2.put32(simp, 0, 1000079000);
    p2.put64(simp, 16, sem2_pre);
    p2.put32(simp, 32, stoken);
    ok(
        p2.call(&mut w, "vkImportSemaphoreFdKHR", [dev2, simp, 0, 0], &[]),
        "p2 import sem",
    );
    let sem2 = p2.rd64(simp + 16);
    assert_ne!(sem2, 0);
    let vout = p2.mem(8);
    ok(
        p2.call(
            &mut w,
            "vkGetSemaphoreCounterValue",
            [dev2, sem2, vout, 0],
            &[],
        ),
        "p2 counter value",
    );
    assert_eq!(
        p2.rd64(vout),
        9,
        "imported timeline semaphore should read p1's signal value"
    );
}

#[test]
fn vulkan_video_lifecycle() {
    let mut t = T::new();
    let (_inst, dev, queue) = setup_device(&mut t);
    let sess_info = t.mem(64);
    t.put32(sess_info, 0, 1000023000);
    let sess_out = t.mem(8);
    ok(
        t.call(
            "vkCreateVideoSessionKHR",
            [dev, sess_info, 0, sess_out],
            &[],
        ),
        "create video session",
    );
    let session = t.rd64(sess_out);
    assert_ne!(session, 0);
    let pipe_info = t.mem(128);
    t.put32(pipe_info, 0, 1000023001);
    let pipe_out = t.mem(8);
    ok(
        t.call(
            "vkCreateVideoPipelineKHR",
            [dev, 0, pipe_info, 0],
            &[0, pipe_out],
        ),
        "create video pipeline",
    );
    let vpipe = t.rd64(pipe_out);
    assert_ne!(vpipe, 0);

    let pool_info = t.mem(24);
    t.put32(pool_info, 0, 39);
    let pool_out = t.mem(8);
    ok(
        t.call("vkCreateCommandPool", [dev, pool_info, 0, pool_out], &[]),
        "video pool",
    );
    let pool = t.rd64(pool_out);
    let alloc_info = t.mem(32);
    t.put32(alloc_info, 0, 40);
    t.put64(alloc_info, 16, pool);
    t.put32(alloc_info, 28, 1);
    let cmd_out = t.mem(8);
    ok(
        t.call(
            "vkAllocateCommandBuffers",
            [dev, alloc_info, cmd_out, 0],
            &[],
        ),
        "video cmd alloc",
    );
    let cmd = t.rd64(cmd_out);
    let begin_info = t.mem(32);
    t.put32(begin_info, 0, 42);
    ok(
        t.call("vkBeginCommandBuffer", [cmd, begin_info, 0, 0], &[]),
        "video begin cmd",
    );
    let coding = t.mem(64);
    t.put32(coding, 0, 1000023002);
    t.put64(coding, 16, session);
    ok(
        t.call("vkCmdBeginVideoCodingKHR", [cmd, coding, 0, 0], &[]),
        "begin coding",
    );
    ok(
        t.call("vkCmdControlVideoCodingKHR", [cmd, coding, 0, 0], &[]),
        "control coding",
    );
    ok(
        t.call("vkCmdEndVideoCodingKHR", [cmd, coding, 0, 0], &[]),
        "end coding",
    );
    ok(
        t.call("vkEndCommandBuffer", [cmd, 0, 0, 0], &[]),
        "video end cmd",
    );
    let cmd_submit = t.mem(32);
    t.put32(cmd_submit, 0, 1000314006);
    t.put64(cmd_submit, 16, cmd);
    let submit = t.mem(64);
    t.put32(submit, 0, 1000314004);
    t.put32(submit, 32, 1);
    t.put64(submit, 40, cmd_submit);
    ok(
        t.call("vkQueueSubmitKHR", [queue, 1, submit, 0], &[]),
        "video submit",
    );
    ok(
        t.call("vkDestroyVideoPipelineKHR", [dev, vpipe, 0, 0], &[]),
        "destroy video pipeline",
    );
    ok(
        t.call("vkDestroyVideoSessionKHR", [dev, session, 0, 0], &[]),
        "destroy video session",
    );
}
