//! Procedural (AABB) hits in a ray-tracing pipeline: the intersection shader's
//! `reportIntersectionEXT` calls become candidates with their own t, hit kind
//! and hit attributes; any-hit can reject one; the closest survivor reaches
//! closest-hit. Runs the SPIR-V interpreter directly (no guest ABI).
use loos_winrt::spirv::{run, AccelData, Ctx, Module, RAabb, RtHitGroup, RtInfo};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

fn module(bytes: &[u8]) -> Rc<Module> {
    let words: Vec<u32> = bytes
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    Rc::new(Module::parse(&words).expect("parse spirv"))
}

#[test]
fn procedural_hits_report_kind_attrs_and_anyhit_rejection() {
    let rgen = module(include_bytes!("../../../tests/win/shaders/proc.rgen.spv"));
    let group = RtHitGroup {
        closest: Some(module(include_bytes!(
            "../../../tests/win/shaders/proc.rchit.spv"
        ))),
        anyhit: Some(module(include_bytes!(
            "../../../tests/win/shaders/proc.rahit.spv"
        ))),
        intersection: Some(module(include_bytes!(
            "../../../tests/win/shaders/proc.rint.spv"
        ))),
    };
    let ident = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let accel = AccelData {
        tris: Vec::new(),
        aabbs: vec![RAabb {
            min: [-1.0; 3],
            max: [1.0; 3],
            prim: 0,
            geom: 0,
            opaque: false,
            custom: 0,
            inst_id: 0,
            sbt: 0,
            mask: 0xff,
            flags: 0,
            o2w: ident,
            w2o: ident,
        }],
    };
    let rt = RtInfo {
        raygen: Some(rgen.clone()),
        miss: Vec::new(),
        hits: vec![group],
        callable: Vec::new(),
        group_handles: Vec::new(),
        miss_sbt: Vec::new(),
        hit_sbt: vec![(2, 0)],
        callable_sbt: Vec::new(),
    };
    let var = |storage: u32| {
        *rgen
            .vars()
            .iter()
            .find(|(_, i)| i.storage == storage)
            .expect("variable")
            .0
    };
    let (accel_var, buf_var) = (var(0), var(12));
    let out = Rc::new(RefCell::new(vec![0u8; 16]));
    let mut ext = BTreeMap::new();
    ext.insert(buf_var, out.clone());
    let mut accels = BTreeMap::new();
    accels.insert(accel_var, Rc::new(accel));
    let ctx = Ctx {
        externals: Rc::new(ext),
        accels: Rc::new(accels),
        rt: Some(Rc::new(rt)),
        launch_size: [1, 1, 1],
        ..Ctx::default()
    };
    run(&rgen, 5313, ctx).expect("raygen runs");
    let b = out.borrow();
    let f = |i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
    let got = [f(0), f(1), f(2), f(3)];
    assert_eq!(got, [4.5, 3.0, 0.75, 1.0], "(t, hitKind, attr, hit)");
}
