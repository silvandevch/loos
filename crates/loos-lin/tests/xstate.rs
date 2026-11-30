//! AVX (XSAVE) state across signals, in its own test binary: the enabled XSAVE features are a process-wide setting.
mod common;
use common::*;
use loos_lin::sys::*;

#[test]
fn signal_frame_carries_and_restores_avx_state() {
    set_xstate(7, 832); // x87 | SSE | AVX, as the kernel reports on an AVX machine
    let mut sys = new_sys();
    sys.fs.add_file("/bin/nop", &elf_exec(&[0x0F, 0x05], 0x4000), 0o755);
    let pid = sys.spawn("/bin/nop", &[sh("nop")], &[]).unwrap();
    let act = 0x10_0000;
    {
        let m = &mut sys.process_mut(pid).unwrap().mem;
        m.map_fixed(act, 0x1000, 3, &[], "scratch").unwrap();
        m.write_u64(act, 0x400100).unwrap();
        m.write_u64(act + 8, 0x0400_0000).unwrap(); // SA_RESTORER
        m.write_u64(act + 16, 0x400200).unwrap();
    }
    assert_eq!(sys.syscall(pid, 13, [10, act, 0, 8, 0, 0]), Sys::Ret(0)); // SIGUSR1
    // The interrupted code had live upper YMM halves.
    sys.thread_mut(pid).unwrap().fx[576..608].fill(0xab);
    sys.thread_mut(pid).unwrap().fx[512] = 7;
    assert_eq!(sys.syscall(pid, 62, [pid as u64, 10, 0, 0, 0, 0]), Sys::Ret(0)); // kill
    assert_eq!(sys.deliver_signal(pid), Delivery::Handler(10));
    let t = sys.thread(pid).unwrap().clone();
    assert!(t.fx[576..608].iter().all(|&b| b == 0), "handler starts with clean AVX state");
    let m = &mut sys.process_mut(pid).unwrap().mem;
    let fp = m.read_u64(t.regs.rdx + 40 + 23 * 8).unwrap();
    assert_eq!(fp % 64, 0, "XSAVE image is 64-byte aligned");
    assert_eq!(m.read_u32(fp + 464).unwrap(), 0x4650_5853, "FP_XSTATE_MAGIC1");
    assert_eq!(m.read_u32(fp + 480).unwrap(), 832, "xstate_size");
    assert_eq!(m.read_u32(fp + 832).unwrap(), 0x4650_5845, "FP_XSTATE_MAGIC2");
    assert_eq!(m.read_u64(fp + 512).unwrap() & 4, 4, "XSTATE_BV has AVX");
    assert_eq!(m.read_u64(t.regs.rdx).unwrap() & 1, 1, "UC_FP_XSTATE");
    // A corrupted header from user memory must not reach XRSTOR in the kernel.
    m.write_u64(fp + 520, 0xffff).unwrap();
    sys.thread_mut(pid).unwrap().regs.rsp += 8;
    assert_eq!(sys.syscall(pid, 15, [0; 6]), Sys::Restored);
    let fx = &sys.thread(pid).unwrap().fx;
    assert!(fx[576..608].iter().all(|&b| b == 0xab), "sigreturn restores upper YMM halves");
    assert!(fx[520..576].iter().all(|&b| b == 0), "reserved header cleared");
    assert_eq!(fx[512] & 3, 3);
}

#[test]
fn normalize_fills_components_the_cpu_left_in_init_state() {
    set_xstate(7, 832);
    let mut fx = fx_default();
    fx[0] = 0; // stale bytes XSAVE did not write
    fx[160..176].fill(0x55);
    fx[576..592].fill(0x66);
    fx[512..520].copy_from_slice(&0u64.to_le_bytes()); // all components in init state
    fx_normalize(&mut fx);
    assert_eq!(&fx[0..2], &[0x7f, 0x03]);
    assert!(fx[160..176].iter().all(|&b| b == 0) && fx[576..592].iter().all(|&b| b == 0));
    assert_eq!(fx[512], 7);
}
