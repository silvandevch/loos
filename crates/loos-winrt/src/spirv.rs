//! Minimal SPIR-V executor: runs one shader invocation (one vertex, one fragment, or one
//! compute thread) of a module produced by glslang/shaderc-class compilers. It is deliberately
//! small and fast - SSA values are flat scalar vectors, variable storage is byte memory laid out
//! with the module's own decorations (Offset/ArrayStride/MatrixStride) when present, and the
//! instruction set covers the arithmetic, control-flow and memory ops that ordinary GLSL/HLSL
//! compiles to. Anything outside that set returns `Err`, and the caller falls back to fixed
//! attribute passthrough rather than failing the draw.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

type Mem = Rc<RefCell<Vec<u8>>>;

/// Flat scalar list of an SSA value: inline storage for the overwhelmingly
/// common 0–4 scalar cases (scalars, vectors, bool), heap only beyond that.
/// Cloning a `Val` is then a memcpy with no allocation — the interpreter
/// clones operands constantly, so this is the main hot-path optimisation.
#[derive(Clone, Debug)]
pub enum SmallVals {
    Inline { buf: [Scalar; 4], len: u8 },
    Heap(Vec<Scalar>),
}

impl SmallVals {
    pub fn new() -> Self {
        SmallVals::Inline {
            buf: [Scalar::U(0); 4],
            len: 0,
        }
    }
    pub fn from_slice(s: &[Scalar]) -> Self {
        if s.len() <= 4 {
            let mut buf = [Scalar::U(0); 4];
            buf[..s.len()].copy_from_slice(s);
            SmallVals::Inline {
                buf,
                len: s.len() as u8,
            }
        } else {
            SmallVals::Heap(s.to_vec())
        }
    }
    pub fn as_slice(&self) -> &[Scalar] {
        match self {
            SmallVals::Inline { buf, len } => &buf[..*len as usize],
            SmallVals::Heap(v) => v.as_slice(),
        }
    }
    pub fn as_mut_slice(&mut self) -> &mut [Scalar] {
        match self {
            SmallVals::Inline { buf, len } => &mut buf[..*len as usize],
            SmallVals::Heap(v) => v.as_mut_slice(),
        }
    }
    pub fn push(&mut self, x: Scalar) {
        match self {
            SmallVals::Inline { buf, len } if (*len as usize) < 4 => {
                buf[*len as usize] = x;
                *len += 1;
            }
            SmallVals::Inline { .. } => {
                let this = core::mem::replace(self, SmallVals::new());
                match this {
                    SmallVals::Inline { buf, len } => {
                        let mut v = buf[..len as usize].to_vec();
                        v.push(x);
                        *self = SmallVals::Heap(v);
                    }
                    SmallVals::Heap(mut v) => {
                        v.push(x);
                        *self = SmallVals::Heap(v);
                    }
                }
            }
            SmallVals::Heap(v) => v.push(x),
        }
    }
    pub fn resize(&mut self, n: usize, val: Scalar) {
        if n <= 4 {
            match self {
                SmallVals::Inline { buf, len } => {
                    let cur = *len as usize;
                    if n > cur {
                        for i in cur..n {
                            buf[i] = val;
                        }
                    }
                    *len = n as u8;
                }
                SmallVals::Heap(v) => {
                    v.resize(n, val);
                    if v.len() <= 4 {
                        *self = SmallVals::from_slice(v);
                    }
                }
            }
        } else {
            let mut v = self.as_slice().to_vec();
            v.resize(n, val);
            *self = SmallVals::Heap(v);
        }
    }
    pub fn truncate(&mut self, n: usize) {
        match self {
            SmallVals::Inline { len, .. } => {
                if (n as u8) < *len {
                    *len = n as u8;
                }
            }
            SmallVals::Heap(v) => v.truncate(n),
        }
    }
    pub fn iter(&self) -> core::slice::Iter<'_, Scalar> {
        self.as_slice().iter()
    }
}

impl Default for SmallVals {
    fn default() -> Self {
        SmallVals::new()
    }
}

impl core::ops::Deref for SmallVals {
    type Target = [Scalar];
    fn deref(&self) -> &[Scalar] {
        self.as_slice()
    }
}

impl core::ops::DerefMut for SmallVals {
    fn deref_mut(&mut self) -> &mut [Scalar] {
        self.as_mut_slice()
    }
}

impl From<Vec<Scalar>> for SmallVals {
    fn from(v: Vec<Scalar>) -> Self {
        if v.len() <= 4 {
            SmallVals::from_slice(&v)
        } else {
            SmallVals::Heap(v)
        }
    }
}

impl From<&[Scalar]> for SmallVals {
    fn from(s: &[Scalar]) -> Self {
        SmallVals::from_slice(s)
    }
}

impl FromIterator<Scalar> for SmallVals {
    fn from_iter<T: IntoIterator<Item = Scalar>>(iter: T) -> Self {
        let mut out = SmallVals::new();
        out.extend(iter);
        out
    }
}

impl Extend<Scalar> for SmallVals {
    fn extend<T: IntoIterator<Item = Scalar>>(&mut self, iter: T) {
        for x in iter {
            self.push(x);
        }
    }
}

impl<'a> IntoIterator for &'a SmallVals {
    type Item = &'a Scalar;
    type IntoIter = core::slice::Iter<'a, Scalar>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl IntoIterator for SmallVals {
    type Item = Scalar;
    type IntoIter = alloc::vec::IntoIter<Scalar>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().to_vec().into_iter()
    }
}

impl PartialEq for SmallVals {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// One scalar value. Which variant is live follows the SPIR-V type of the value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scalar {
    /// Unsigned integer (also bool, 0/1).
    U(u64),
    /// Signed integer.
    I(i64),
    /// 32-bit float.
    F(f32),
    /// 64-bit float.
    D(f64),
}

impl Scalar {
    /// As a float (integer values convert numerically).
    pub fn f(self) -> f32 {
        match self {
            Scalar::U(v) => v as f32,
            Scalar::I(v) => v as f32,
            Scalar::F(v) => v,
            Scalar::D(v) => v as f32,
        }
    }
    /// As a signed integer.
    pub fn i(self) -> i64 {
        match self {
            Scalar::U(v) => v as i64,
            Scalar::I(v) => v,
            Scalar::F(v) => v as i64,
            Scalar::D(v) => v as i64,
        }
    }
    /// As an unsigned integer.
    pub fn u(self) -> u64 {
        match self {
            Scalar::U(v) => v,
            Scalar::I(v) => v as u64,
            Scalar::F(v) => v as u64,
            Scalar::D(v) => v as u64,
        }
    }
    fn truthy(self) -> bool {
        self.u() != 0
    }
}

const fn zero(ty: &Type) -> Scalar {
    match ty {
        Type::Float { bits: 64 } => Scalar::D(0.0),
        Type::Float { .. } => Scalar::F(0.0),
        Type::Int { signed: true, .. } => Scalar::I(0),
        _ => Scalar::U(0),
    }
}

/// A SPIR-V type (only the subset with a scalar flattening is materialised; the rest is Opaque).
#[derive(Clone, Debug)]
pub enum Type {
    Void,
    Bool,
    Int {
        bits: u32,
        signed: bool,
    },
    Float {
        bits: u32,
    },
    Vector {
        elem: u32,
        count: u32,
    },
    Matrix {
        col: u32,
        count: u32,
    },
    Array {
        elem: u32,
        len: u64,
    },
    RuntimeArray {
        elem: u32,
    },
    Struct(Vec<u32>),
    Pointer {
        storage: u32,
        elem: u32,
    },
    Function {
        ret: u32,
        params: Vec<u32>,
    },
    /// `OpTypeImage`: dimension (0=1D, 1=2D, 2=3D, 3=cube, 5=buffer) and sampled kind
    /// (0=runtime, 1=sampled, 2=storage).
    Image {
        dim: u32,
        sampled: u32,
    },
    /// Cooperative matrix (NV/KHR): component type plus row/col constant ids.
    CoopMatrix {
        comp: u32,
        rows: u32,
        cols: u32,
    },
    /// `OpTypeRayQueryKHR`.
    RayQuery,
    /// `OpTypeAccelerationStructureKHR`.
    AccelerationStructure,
    /// `OpTypeSampler`.
    Sampler,
    /// `OpTypeSampledImage` wrapping an image type id.
    SampledImage {
        image: u32,
    },
    Opaque,
}

/// A value: flat scalars plus an optional pointer (variable id + frame + byte offset).
#[derive(Clone, Debug)]
pub struct Val {
    pub ty: u32,
    pub v: SmallVals,
    pub ptr: Option<Ptr>,
}

#[derive(Clone, Copy, Debug)]
pub struct Ptr {
    pub var: u32,
    pub frame: u64,
    pub off: usize,
    pub elem: u32,
}

#[derive(Clone, Debug)]
struct Instr {
    op: u32,
    ops: Vec<u32>,
    /// Predecoded at parse end: arith result kind (0 int, 1 float, 2 double;
    /// for OpLoad: 1 = result type is a pointer).
    kind: u8,
    /// Predecoded constant prefix of an access chain:
    /// (byte offset, type after prefix, final elem type, #constant indices).
    chain: Option<(usize, u32, u32, usize)>,
    /// Predecoded branch targets (true, false) as instruction indices;
    /// u32::MAX = unresolved (fall back to the labels map at runtime).
    branch: (u32, u32),
}

#[derive(Clone, Debug)]
struct Function {
    instrs: Vec<Instr>,
    labels: BTreeMap<u32, usize>,
    params: Vec<u32>,
}

/// One `OpEntryPoint`.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Execution model (0 vertex, 4 fragment, 5 compute, ...).
    pub model: u32,
    pub func: u32,
    pub vars: Vec<u32>,
}

/// A global `OpVariable`.
#[derive(Clone, Debug)]
pub struct VarInfo {
    pub pointee: u32,
    pub storage: u32,
    /// The `OpTypePointer` type id of the variable.
    pub ptr_ty: u32,
}

/// A parsed SPIR-V module.
#[derive(Clone)]
pub struct Module {
    types: BTreeMap<u32, Type>,
    consts: BTreeMap<u32, Val>,
    funcs: BTreeMap<u32, Rc<Function>>,
    entries: Vec<Entry>,
    vars: BTreeMap<u32, VarInfo>,
    decor: BTreeMap<u32, BTreeMap<u32, Vec<u32>>>,
    member_decor: BTreeMap<(u32, u32), BTreeMap<u32, Vec<u32>>>,
    ext_sets: BTreeMap<u32, alloc::string::String>,
    pub workgroup_size: [u32; 3],
    /// Entry-point execution modes by function id: (mode, operands).
    modes: BTreeMap<u32, Vec<(u32, Vec<u32>)>>,
    // Layout caches precomputed at parse end: size_of/struct_member_offset/
    // array_stride otherwise recompute recursively (with decoration lookups)
    // on every access chain, load and store of every invocation.
    sizes: BTreeMap<u32, usize>,
    aligns: BTreeMap<u32, usize>,
    offsets: BTreeMap<u32, Vec<usize>>,
    strides: BTreeMap<u32, usize>,
}

// Decoration numbers.
const DEC_BUILTIN: u32 = 11;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;
// Storage classes.
pub const SC_INPUT: u32 = 1;
pub const SC_OUTPUT: u32 = 3;
pub const SC_PUSH_CONSTANT: u32 = 9;

fn round_up(v: usize, a: usize) -> usize {
    if a == 0 {
        v
    } else {
        v.div_ceil(a) * a
    }
}

impl Module {
    /// Parses and validates a SPIR-V binary (magic + schema word 0). `Err(())` on any mismatch.
    pub fn parse(words: &[u32]) -> Result<Module, ()> {
        if words.len() < 5 || words[0] != 0x0723_0203 || words[4] != 0 {
            return Err(());
        }
        let mut m = Module {
            types: BTreeMap::new(),
            consts: BTreeMap::new(),
            funcs: BTreeMap::new(),
            entries: Vec::new(),
            vars: BTreeMap::new(),
            decor: BTreeMap::new(),
            member_decor: BTreeMap::new(),
            ext_sets: BTreeMap::new(),
            modes: BTreeMap::new(),
            workgroup_size: [1, 1, 1],
            sizes: BTreeMap::new(),
            aligns: BTreeMap::new(),
            offsets: BTreeMap::new(),
            strides: BTreeMap::new(),
        };
        let mut cur_func: Option<(u32, Function)> = None;
        let mut i = 5usize;
        while i < words.len() {
            let w = words[i];
            let op = w & 0xffff;
            let wc = (w >> 16) as usize;
            if wc == 0 || i + wc > words.len() {
                return Err(());
            }
            let o = &words[i + 1..i + wc];
            let push = |m: &mut Module, f: &mut Option<(u32, Function)>| {
                if let Some((id, mut fun)) = f.take() {
                    enrich_function(m, &mut fun);
                    m.funcs.insert(id, Rc::new(fun));
                }
            };
            match op {
                54 => {
                    // OpFunction: result type, result id, control, function type.
                    push(&mut m, &mut cur_func);
                    if o.len() < 4 {
                        return Err(());
                    }
                    cur_func = Some((
                        o[1],
                        Function {
                            instrs: Vec::new(),
                            labels: BTreeMap::new(),
                            params: Vec::new(),
                        },
                    ));
                    i += wc;
                    continue;
                }
                56 => push(&mut m, &mut cur_func),
                _ => {}
            }
            if let Some((_, fun)) = cur_func.as_mut() {
                fun.instrs.push(Instr {
                    op,
                    ops: o.to_vec(),
                    kind: 0,
                    chain: None,
                    branch: (u32::MAX, u32::MAX),
                });
                if op == 248 {
                    if let Some(&lab) = o.first() {
                        let at = fun.instrs.len() - 1;
                        fun.labels.insert(lab, at);
                    }
                }
                if op == 55 && o.len() >= 2 {
                    // OpFunctionParameter result id (precomputed: exec() otherwise rescans)
                    fun.params.push(o[1]);
                }
            } else {
                m.global(op, o)?;
            }
            i += wc;
        }
        if let Some((id, mut fun)) = cur_func.take() {
            enrich_function(&m, &mut fun);
            m.funcs.insert(id, Rc::new(fun));
        }
        // Precompute layout caches (sizes/aligns/offsets/strides).
        let type_ids: Vec<u32> = m.types.keys().copied().collect();
        for id in &type_ids {
            let (sz, al) = (m.size_of(*id), m.align_of(*id));
            m.sizes.insert(*id, sz);
            m.aligns.insert(*id, al);
        }
        for id in &type_ids {
            match m.types.get(id) {
                Some(Type::Struct(ms)) => {
                    let ms = ms.clone();
                    let offs: Vec<usize> = (0..ms.len() as u32)
                        .map(|i| m.struct_member_offset(*id, i))
                        .collect();
                    m.offsets.insert(*id, offs);
                }
                Some(Type::Array { .. }) | Some(Type::RuntimeArray { .. }) => {
                    let st = m.array_stride_of(*id);
                    m.strides.insert(*id, st);
                }
                _ => {}
            }
        }
        Ok(m)
    }

    fn global(&mut self, op: u32, o: &[u32]) -> Result<(), ()> {
        match op {
            15 => {
                // OpEntryPoint model entry name vars...
                if o.len() < 3 {
                    return Err(());
                }
                self.entries.push(Entry {
                    model: o[0],
                    func: o[1],
                    vars: o[3..].to_vec(),
                });
            }
            16 => {
                // OpExecutionMode entry mode operands... LocalSize = 17.
                if o.len() >= 5 && o[1] == 17 {
                    self.workgroup_size = [o[2].max(1), o[3].max(1), o[4].max(1)];
                }
                if o.len() >= 2 {
                    self.modes
                        .entry(o[0])
                        .or_default()
                        .push((o[1], o[2..].to_vec()));
                }
            }
            19 => {
                if o.is_empty() {
                    return Err(());
                }
                self.types.insert(o[0], Type::Void);
            }
            20 => {
                if o.is_empty() {
                    return Err(());
                }
                self.types.insert(o[0], Type::Bool);
            }
            21 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::Int {
                        bits: o[1],
                        signed: o[2] != 0,
                    },
                );
            }
            22 => {
                if o.len() < 2 {
                    return Err(());
                }
                self.types.insert(o[0], Type::Float { bits: o[1] });
            }
            23 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::Vector {
                        elem: o[1],
                        count: o[2],
                    },
                );
            }
            24 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::Matrix {
                        col: o[1],
                        count: o[2],
                    },
                );
            }
            25 => {
                // OpTypeImage sampled-type dim depth arrayed ms sampled [format [access]]
                let dim = if o.len() > 2 { o[2] } else { 1 };
                let sampled = if o.len() > 6 { o[6] } else { 0 };
                self.types.insert(o[0], Type::Image { dim, sampled });
            }
            26 => {
                self.types.insert(o[0], Type::Sampler);
            }
            27 => {
                self.types.insert(o[0], Type::SampledImage { image: o[1] });
            }
            4472 => {
                self.types.insert(o[0], Type::RayQuery);
            }
            5341 => {
                self.types.insert(o[0], Type::AccelerationStructure);
            }
            5358 => {
                // OpTypeCooperativeMatrixNV: id component-type scope rows cols
                if o.len() < 5 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::CoopMatrix {
                        comp: o[1],
                        rows: o[3],
                        cols: o[4],
                    },
                );
            }
            4456 => {
                // OpTypeCooperativeMatrixKHR: id component-type scope rows cols use
                if o.len() < 5 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::CoopMatrix {
                        comp: o[1],
                        rows: o[3],
                        cols: o[4],
                    },
                );
            }
            31 => {
                self.types.insert(o[0], Type::Opaque);
            }
            28 => {
                let len = self
                    .consts
                    .get(&o[2])
                    .map_or(0, |v| v.v.first().map_or(0, |s| s.u()));
                self.types.insert(o[0], Type::Array { elem: o[1], len });
            }
            29 => {
                self.types.insert(o[0], Type::RuntimeArray { elem: o[1] });
            }
            30 => {
                self.types.insert(o[0], Type::Struct(o[1..].to_vec()));
            }
            32 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::Pointer {
                        storage: o[1],
                        elem: o[2],
                    },
                );
            }
            33 => {
                if o.len() < 2 {
                    return Err(());
                }
                self.types.insert(
                    o[0],
                    Type::Function {
                        ret: o[1],
                        params: o[2..].to_vec(),
                    },
                );
            }
            11 => {
                // OpExtInstImport id "name"
                let mut bytes = Vec::new();
                'outer: for &wd in &o[1..] {
                    for b in wd.to_le_bytes() {
                        if b == 0 {
                            break 'outer;
                        }
                        bytes.push(b);
                    }
                }
                self.ext_sets.insert(
                    o[0],
                    alloc::string::String::from_utf8_lossy(&bytes).into_owned(),
                );
            }
            41 | 42 => {
                self.consts.insert(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U(if op == 41 { 1 } else { 0 })]),
                        ptr: None,
                    },
                );
            }
            43 => {
                // OpConstant type id words...
                let ty = self.types.get(&o[0]).cloned().ok_or(())?;
                let vals = read_const_scalars(&ty, &o[2..]);
                self.consts.insert(
                    o[1],
                    Val {
                        ty: o[0],
                        v: vals.into(),
                        ptr: None,
                    },
                );
            }
            44 => {
                let mut v = Vec::new();
                for &c in &o[2..] {
                    v.extend(self.consts.get(&c).ok_or(())?.v.iter().copied());
                }
                self.consts.insert(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None,
                    },
                );
            }
            46 => {
                let ty = self.types.get(&o[0]).cloned().ok_or(())?;
                let n = self.scalar_count_ty(&ty);
                let z = zero(&ty);
                self.consts.insert(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from(alloc::vec![z; n]),
                        ptr: None,
                    },
                );
            }
            59 => {
                // OpVariable (global): pointer type, id, storage class[, initializer].
                if o.len() < 3 {
                    return Err(());
                }
                let pointee = match self.types.get(&o[0]) {
                    Some(Type::Pointer { elem, .. }) => *elem,
                    _ => return Err(()),
                };
                self.vars.insert(
                    o[1],
                    VarInfo {
                        pointee,
                        storage: o[2],
                        ptr_ty: o[0],
                    },
                );
            }
            71 => {
                if o.len() >= 2 {
                    self.decor
                        .entry(o[0])
                        .or_default()
                        .insert(o[1], o[2..].to_vec());
                }
            }
            72 => {
                if o.len() >= 3 {
                    self.member_decor
                        .entry((o[0], o[1]))
                        .or_default()
                        .insert(o[2], o[3..].to_vec());
                }
            }
            73 => {
                self.decor.entry(o[0]).or_default();
            }
            _ => {}
        }
        Ok(())
    }

    fn decor_of(&self, target: u32, dec: u32) -> Option<u32> {
        self.decor
            .get(&target)
            .and_then(|d| d.get(&dec))
            .and_then(|v| v.first())
            .copied()
    }
    fn member_decor_of(&self, ty: u32, member: u32, dec: u32) -> Option<u32> {
        self.member_decor
            .get(&(ty, member))
            .and_then(|d| d.get(&dec))
            .and_then(|v| v.first())
            .copied()
    }

    /// Decoration value of a variable/member, if any.
    pub fn decoration(&self, var: u32, dec: u32) -> Option<u32> {
        self.decor_of(var, dec)
    }
    /// Location decoration of a variable.
    pub fn location(&self, var: u32) -> Option<u32> {
        self.decor_of(var, DEC_LOCATION)
    }
    /// BuiltIn decoration of a variable.
    pub fn builtin(&self, var: u32) -> Option<u32> {
        self.decor_of(var, DEC_BUILTIN)
    }
    /// The entry point for an execution model (0 vertex, 4 fragment, 5 compute).
    pub fn entry(&self, model: u32) -> Option<&Entry> {
        self.entries.iter().find(|e| e.model == model)
    }
    /// Execution modes declared for an entry-point function: (mode, operands) pairs.
    pub fn entry_modes(&self, func: u32) -> &[(u32, Vec<u32>)] {
        self.modes.get(&func).map(|v| v.as_slice()).unwrap_or(&[])
    }
    /// Type of a type id, when known.
    pub fn type_info(&self, ty: u32) -> Option<&Type> {
        self.types.get(&ty)
    }
    /// Element type of an array/runtime-array type.
    pub fn array_elem(&self, ty: u32) -> Option<u32> {
        match self.types.get(&ty) {
            Some(Type::Array { elem, .. }) | Some(Type::RuntimeArray { elem }) => Some(*elem),
            _ => None,
        }
    }
    /// Stride between array elements in this module's layout.
    pub fn array_stride_of(&self, array_ty: u32) -> usize {
        match self.types.get(&array_ty) {
            Some(Type::Array { elem, .. }) => self.array_stride(*elem, Some(array_ty)),
            Some(Type::RuntimeArray { elem }) => self.array_stride(*elem, Some(array_ty)),
            _ => 0,
        }
    }
    /// BuiltIn decoration of a struct member.
    pub fn member_builtin(&self, ty: u32, member: u32) -> Option<u32> {
        self.member_decor_of(ty, member, DEC_BUILTIN)
    }
    /// Location decoration of a struct member.
    pub fn member_location(&self, ty: u32, member: u32) -> Option<u32> {
        self.member_decor_of(ty, member, DEC_LOCATION)
    }
    /// Global variables (id -> info).
    pub fn vars(&self) -> &BTreeMap<u32, VarInfo> {
        &self.vars
    }
    /// Pointee type id of a pointer type.
    pub fn pointee(&self, ptr_ty: u32) -> Option<u32> {
        match self.types.get(&ptr_ty) {
            Some(Type::Pointer { elem, .. }) => Some(*elem),
            _ => None,
        }
    }

    pub(crate) fn scalar_count_ty(&self, ty: &Type) -> usize {
        match ty {
            Type::Void
            | Type::Opaque
            | Type::Pointer { .. }
            | Type::Function { .. }
            | Type::Image { .. }
            | Type::Sampler
            | Type::SampledImage { .. }
            | Type::RayQuery
            | Type::AccelerationStructure => 0,
            Type::Bool | Type::Int { .. } | Type::Float { .. } => 1,
            Type::Vector { elem, count } => (*count as usize) * self.scalar_count(*elem),
            Type::Matrix { col, count } => (*count as usize) * self.scalar_count(*col),
            Type::Array { elem, len } => (*len as usize) * self.scalar_count(*elem),
            Type::RuntimeArray { .. } => 0,
            Type::CoopMatrix { comp, rows, cols } => {
                self.coop_dim(*rows) * self.coop_dim(*cols) * self.scalar_count(*comp)
            }
            Type::Struct(ms) => ms.iter().map(|m| self.scalar_count(*m)).sum(),
        }
    }
    /// Resolves a cooperative-matrix dimension constant id to its value.
    pub fn coop_dim(&self, id: u32) -> usize {
        self.consts
            .get(&id)
            .and_then(|v| v.v.first())
            .map_or(0, |s| s.u() as usize)
    }
    /// Number of scalars in a flattened value of type `ty`.
    pub fn scalar_count(&self, ty: u32) -> usize {
        self.types.get(&ty).map_or(0, |t| self.scalar_count_ty(t))
    }
    fn align_of_ty(&self, ty: &Type) -> usize {
        match ty {
            Type::Bool => 4,
            Type::Int { bits, .. } | Type::Float { bits, .. } => ((bits / 8) as usize).max(1),
            Type::Vector { elem, count } => {
                let es = self.types.get(elem).map_or(4, |t| self.align_of_ty(t));
                let total = es * (*count as usize);
                let mut a = 1;
                while a < total && a < 16 {
                    a *= 2;
                }
                a.max(es)
            }
            Type::Matrix { col, .. } => self.types.get(col).map_or(4, |t| self.align_of_ty(t)),
            Type::Array { elem, .. } | Type::RuntimeArray { elem } => {
                self.types.get(elem).map_or(4, |t| self.align_of_ty(t))
            }
            Type::CoopMatrix { comp, .. } => self.align_of(*comp),
            Type::Struct(ms) => ms.iter().map(|m| self.align_of(*m)).max().unwrap_or(4),
            _ => 4,
        }
    }
    pub(crate) fn align_of(&self, ty: u32) -> usize {
        if let Some(a) = self.aligns.get(&ty) {
            return *a;
        }
        self.types.get(&ty).map_or(4, |t| self.align_of_ty(t))
    }
    fn size_of_ty(&self, ty: &Type) -> usize {
        match ty {
            Type::Void
            | Type::Opaque
            | Type::Function { .. }
            | Type::Pointer { .. }
            | Type::Image { .. }
            | Type::Sampler
            | Type::SampledImage { .. } => 0,
            Type::Bool => 4,
            Type::Int { bits, .. } | Type::Float { bits, .. } => (bits / 8) as usize,
            Type::Vector { elem, count } => {
                self.types.get(elem).map_or(4, |t| self.size_of_ty(t)) * (*count as usize)
            }
            Type::Matrix { col: _, count } => self.matrix_col_stride_ty(ty) * (*count as usize),
            Type::Array { elem, len } => self.array_stride(*elem, None) * (*len as usize),
            Type::RuntimeArray { .. } => 0,
            Type::CoopMatrix { comp, rows, cols } => {
                self.coop_dim(*rows) * self.coop_dim(*cols) * self.size_of(*comp)
            }
            Type::RayQuery | Type::AccelerationStructure => 0,
            Type::Struct(ms) => {
                // Layout without the struct's own id (decorated offsets need it):
                // packed with per-member alignment, the same rule `packed_offset` uses.
                let mut end = 0usize;
                for m in ms.iter() {
                    end = round_up(end, self.align_of(*m)) + self.size_of(*m);
                }
                round_up(end, self.align_of_ty(ty))
            }
        }
    }
    /// Byte size of a value of type `ty` in the layout this module uses.
    pub fn size_of(&self, ty: u32) -> usize {
        if let Some(s) = self.sizes.get(&ty) {
            return *s;
        }
        // Structs need their id so decorated member offsets can be honoured.
        if let Some(Type::Struct(ms)) = self.types.get(&ty).cloned() {
            let mut end = 0usize;
            for (i, m) in ms.iter().enumerate() {
                end = self.struct_member_offset(ty, i as u32) + self.size_of(*m);
            }
            return round_up(end, self.align_of(ty));
        }
        self.types.get(&ty).map_or(0, |t| self.size_of_ty(t))
    }
    fn matrix_col_stride_ty(&self, ty: &Type) -> usize {
        match ty {
            Type::Matrix { col, .. } => {
                let c = self.types.get(col).cloned().unwrap_or(Type::Opaque);
                round_up(self.size_of_ty(&c), self.align_of_ty(&c))
            }
            _ => 0,
        }
    }
    fn array_stride(&self, elem: u32, array_ty: Option<u32>) -> usize {
        if let Some(at) = array_ty {
            if let Some(s) = self.strides.get(&at) {
                return *s;
            }
            if let Some(s) = self.decor_of(at, DEC_ARRAY_STRIDE) {
                return s as usize;
            }
        }
        round_up(self.size_of(elem), self.align_of(elem))
    }
    /// Byte offset of struct member `idx` of type `struct_ty` (decor Offset wins).
    pub fn struct_member_offset(&self, struct_ty: u32, idx: u32) -> usize {
        if let Some(offs) = self.offsets.get(&struct_ty) {
            return offs.get(idx as usize).copied().unwrap_or(0);
        }
        if let Some(o) = self.member_decor_of(struct_ty, idx, DEC_OFFSET) {
            return o as usize;
        }
        self.packed_offset(struct_ty, idx)
    }
    fn packed_offset(&self, struct_ty: u32, idx: u32) -> usize {
        let Some(Type::Struct(ms)) = self.types.get(&struct_ty) else {
            return 0;
        };
        let mut end = 0usize;
        for (i, m) in ms.iter().enumerate() {
            if i as u32 == idx {
                return round_up(end, self.align_of(*m));
            }
            end = round_up(end, self.align_of(*m)) + self.size_of(*m);
        }
        end
    }

    /// Finds an output storage slot: `(variable, byte offset, value type)` for a BuiltIn.
    pub fn output_builtin(&self, builtin: u32) -> Option<(u32, usize, u32)> {
        for (&var, info) in &self.vars {
            if info.storage != SC_OUTPUT {
                continue;
            }
            if self.builtin(var) == Some(builtin) {
                return Some((var, 0, info.pointee));
            }
            if let Some(Type::Struct(ms)) = self.types.get(&info.pointee).cloned() {
                for (i, mt) in ms.iter().enumerate() {
                    if self.member_decor_of(info.pointee, i as u32, DEC_BUILTIN) == Some(builtin) {
                        return Some((var, self.struct_member_offset(info.pointee, i as u32), *mt));
                    }
                }
            }
        }
        None
    }

    /// Finds an output storage slot by Location decoration.
    pub fn output_location(&self, loc: u32) -> Option<(u32, usize, u32)> {
        for (&var, info) in &self.vars {
            if info.storage != SC_OUTPUT || self.location(var) != Some(loc) {
                continue;
            }
            return Some((var, 0, info.pointee));
        }
        None
    }

    /// The variable bound to (descriptor set, binding), for uniform/push/storage/image variables.
    pub fn external_var(&self, set: u32, binding: u32) -> Option<u32> {
        self.vars
            .iter()
            .find(|(v, info)| {
                matches!(info.storage, 0 | 2 | 9 | 12)
                    && self.decor_of(**v, DEC_BINDING) == Some(binding)
                    && self.decor_of(**v, DEC_DESCRIPTOR_SET).unwrap_or(0) == set
            })
            .map(|(v, _)| *v)
    }

    fn read_scalar(&self, ty: u32, mem: &[u8], off: usize) -> Scalar {
        let get = |n: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..n {
                v |= u64::from(*mem.get(off + k).unwrap_or(&0)) << (8 * k);
            }
            v
        };
        match self.types.get(&ty) {
            Some(Type::Float { bits: 64 }) => Scalar::D(f64::from_bits(get(8))),
            Some(Type::Float { .. }) => Scalar::F(f32::from_bits(get(4) as u32)),
            Some(Type::Int {
                bits: 64,
                signed: true,
            }) => Scalar::I(get(8) as i64),
            Some(Type::Int { bits: 64, .. }) => Scalar::U(get(8)),
            Some(Type::Int {
                bits: 32,
                signed: true,
            }) => Scalar::I(get(4) as u32 as i32 as i64),
            Some(Type::Int { signed: true, .. }) => Scalar::I(get(2) as u16 as i16 as i64),
            _ => Scalar::U(get(4)),
        }
    }

    fn write_scalar(&self, ty: u32, mem: &mut Vec<u8>, off: usize, v: Scalar) {
        let n = match self.types.get(&ty) {
            Some(Type::Float { bits, .. }) | Some(Type::Int { bits, .. }) => {
                ((bits / 8) as usize).max(1)
            }
            _ => 4,
        };
        if mem.len() < off + n {
            mem.resize(off + n, 0);
        }
        let bits: u64 = match v {
            Scalar::U(x) => x,
            Scalar::I(x) => x as u64,
            Scalar::F(x) => u64::from(x.to_bits()),
            Scalar::D(x) => x.to_bits(),
        };
        for k in 0..n {
            mem[off + k] = (bits >> (8 * k)) as u8;
        }
    }

    fn load_flat(&self, ty: u32, mem: &[u8], off: usize, out: &mut SmallVals) {
        match self.types.get(&ty) {
            Some(Type::Vector { elem, count }) => {
                let (elem, count) = (*elem, *count);
                let es = self.size_of(elem);
                for i in 0..count {
                    self.load_flat(elem, mem, off + i as usize * es, out);
                }
            }
            Some(Type::Matrix { col, count }) => {
                let (col, count) = (*col, *count);
                let stride = self.matrix_col_stride_ty(&Type::Matrix { col, count });
                for i in 0..count {
                    self.load_flat(col, mem, off + i as usize * stride, out);
                }
            }
            Some(Type::Array { elem, len }) => {
                let (elem, len) = (*elem, *len);
                let stride = self.array_stride(elem, Some(ty));
                for i in 0..len as usize {
                    self.load_flat(elem, mem, off + i * stride, out);
                }
            }
            Some(Type::RuntimeArray { elem }) => {
                let elem = *elem;
                let stride = self.array_stride(elem, Some(ty));
                let esz = self.size_of(elem);
                let mut p = off;
                while p + esz <= mem.len() {
                    self.load_flat(elem, mem, p, out);
                    p += stride.max(1);
                }
            }
            Some(Type::Struct(ms)) => {
                for (i, mt) in ms.iter().enumerate() {
                    self.load_flat(*mt, mem, off + self.struct_member_offset(ty, i as u32), out);
                }
            }
            _ => out.push(self.read_scalar(ty, mem, off)),
        }
    }
    fn store_flat(&self, ty: u32, mem: &mut Vec<u8>, off: usize, vals: &[Scalar], cur: &mut usize) {
        match self.types.get(&ty) {
            Some(Type::Vector { elem, count }) => {
                let (elem, count) = (*elem, *count);
                let es = self.size_of(elem);
                for i in 0..count {
                    self.store_flat(elem, mem, off + i as usize * es, vals, cur);
                }
            }
            Some(Type::Matrix { col, count }) => {
                let (col, count) = (*col, *count);
                let stride = self.matrix_col_stride_ty(&Type::Matrix { col, count });
                for i in 0..count {
                    self.store_flat(col, mem, off + i as usize * stride, vals, cur);
                }
            }
            Some(Type::Array { elem, len }) => {
                let (elem, len) = (*elem, *len);
                let stride = self.array_stride(elem, Some(ty));
                for i in 0..len as usize {
                    self.store_flat(elem, mem, off + i * stride, vals, cur);
                }
            }
            Some(Type::RuntimeArray { elem }) => {
                let elem = *elem;
                let stride = self.array_stride(elem, Some(ty));
                let mut p = off;
                while *cur < vals.len() && stride > 0 {
                    self.store_flat(elem, mem, p, vals, cur);
                    p += stride;
                }
            }
            Some(Type::Struct(ms)) => {
                for (i, mt) in ms.iter().enumerate() {
                    self.store_flat(
                        *mt,
                        mem,
                        off + self.struct_member_offset(ty, i as u32),
                        vals,
                        cur,
                    );
                }
            }
            _ => {
                let size = self.size_of(ty).max(4);
                if mem.len() < off + size {
                    mem.resize(off + size, 0);
                }
                let v = vals.get(*cur).copied().unwrap_or(Scalar::U(0));
                self.write_scalar(ty, mem, off, v);
                *cur += 1;
            }
        }
    }

    pub fn read_at(&self, ty: u32, mem: &[u8], off: usize) -> SmallVals {
        // Fast paths for scalars and scalar vectors (the overwhelmingly common
        // load shapes): one type lookup, then direct little-endian decodes.
        let get = |off: usize, n: usize| -> u64 {
            let mut v = 0u64;
            for k in 0..n {
                v |= u64::from(*mem.get(off + k).unwrap_or(&0)) << (8 * k);
            }
            v
        };
        let decode = |elem_ty: &Type, off: usize| -> Scalar {
            match elem_ty {
                Type::Float { bits: 64 } => Scalar::D(f64::from_bits(get(off, 8))),
                Type::Float { .. } => Scalar::F(f32::from_bits(get(off, 4) as u32)),
                Type::Int {
                    bits: 64,
                    signed: true,
                } => Scalar::I(get(off, 8) as i64),
                Type::Int { bits: 64, .. } => Scalar::U(get(off, 8)),
                Type::Int {
                    bits: 32,
                    signed: true,
                } => Scalar::I(get(off, 4) as u32 as i32 as i64),
                Type::Int { signed: true, .. } => Scalar::I(get(off, 2) as u16 as i16 as i64),
                _ => Scalar::U(get(off, 4)),
            }
        };
        match self.types.get(&ty) {
            Some(t @ (Type::Float { .. } | Type::Int { .. })) => {
                SmallVals::from_slice(&[decode(t, off)])
            }
            Some(Type::Vector { elem, count }) => {
                let (elem, count) = (*elem, *count);
                match self.types.get(&elem) {
                    Some(et @ (Type::Float { .. } | Type::Int { .. })) => {
                        let es = self.size_of(elem);
                        let mut v = SmallVals::new();
                        for i in 0..count {
                            v.push(decode(et, off + i as usize * es));
                        }
                        v
                    }
                    _ => {
                        let mut v = SmallVals::new();
                        self.load_flat(ty, mem, off, &mut v);
                        v
                    }
                }
            }
            _ => {
                let mut v = SmallVals::new();
                self.load_flat(ty, mem, off, &mut v);
                v
            }
        }
    }
    /// Writes flattened scalars of `ty` at `off` in `mem`.
    pub fn write_at(&self, ty: u32, mem: &mut Vec<u8>, off: usize, vals: &[Scalar]) {
        // Fast paths mirroring read_at (scalar / scalar-vector shapes).
        match self.types.get(&ty) {
            Some(Type::Float { .. } | Type::Int { .. }) => {
                let size = self.size_of(ty).max(4);
                if mem.len() < off + size {
                    mem.resize(off + size, 0);
                }
                let v = vals.first().copied().unwrap_or(Scalar::U(0));
                self.write_scalar(ty, mem, off, v);
            }
            Some(Type::Vector { elem, count }) => {
                let (elem, count) = (*elem, *count);
                if matches!(
                    self.types.get(&elem),
                    Some(Type::Float { .. } | Type::Int { .. })
                ) {
                    let es = self.size_of(elem);
                    let total = self.size_of(ty).max(4);
                    if mem.len() < off + total {
                        mem.resize(off + total, 0);
                    }
                    for i in 0..count {
                        let v = vals.get(i as usize).copied().unwrap_or(Scalar::U(0));
                        self.write_scalar(elem, mem, off + i as usize * es, v);
                    }
                } else {
                    let mut cur = 0;
                    self.store_flat(ty, mem, off, vals, &mut cur);
                }
            }
            _ => {
                let mut cur = 0;
                self.store_flat(ty, mem, off, vals, &mut cur);
            }
        }
    }
}

fn read_const_scalars(ty: &Type, words: &[u32]) -> Vec<Scalar> {
    match ty {
        Type::Float { bits: 32 } => words
            .iter()
            .map(|w| Scalar::F(f32::from_bits(*w)))
            .collect(),
        Type::Float { bits: 64 } => words
            .chunks_exact(2)
            .map(|p| Scalar::D(f64::from_bits(u64::from(p[0]) | u64::from(p[1]) << 32)))
            .collect(),
        Type::Int {
            bits: 64,
            signed: true,
        } => words
            .chunks_exact(2)
            .map(|p| Scalar::I((u64::from(p[0]) | u64::from(p[1]) << 32) as i64))
            .collect(),
        Type::Int { bits: 64, .. } => words
            .chunks_exact(2)
            .map(|p| Scalar::U(u64::from(p[0]) | u64::from(p[1]) << 32))
            .collect(),
        Type::Int { signed: true, .. } => {
            words.iter().map(|w| Scalar::I(*w as i32 as i64)).collect()
        }
        _ => words.iter().map(|w| Scalar::U(u64::from(*w))).collect(),
    }
}

/// One mip level of a [`Texture`]: dimensions plus byte offset into `Texture::data`.
#[derive(Clone, Copy, Debug)]
pub struct Level {
    /// Width in texels.
    pub w: u32,
    /// Height in texels.
    pub h: u32,
    /// Depth in texels (3D) or 1.
    pub d: u32,
    /// Byte offset of this level's first texel in `Texture::data`.
    pub off: u64,
}

/// An image a shader can sample/fetch/read/write: backing bytes shared with the caller
/// (so storage-image writes are visible after the draw), format, and mip layout.
/// Layout inside `data`: level-major, then array layer, then (sample, y, x) with the
/// sample innermost — the same layout the Vulkan layer uses for its images.
#[derive(Clone)]
pub struct Texture {
    /// Backing bytes (all mip levels, layers and samples).
    pub data: Mem,
    /// Vulkan format enum value.
    pub format: u32,
    /// Image dimension (0=1D, 1=2D, 2=3D, 3=cube, 5=buffer).
    pub dim: u32,
    /// Array layers (cube faces count as 6 layers for view purposes here).
    pub layers: u32,
    /// Multisample count (1 for sampled textures).
    pub samples: u32,
    /// First mip level exposed by the view.
    pub base_level: u32,
    /// Mip levels from `base_level` upward.
    pub levels: Vec<Level>,
}

/// Sampler state for one sampler variable (Vulkan filter/address enums).
#[derive(Clone, Copy, Debug)]
pub struct SamplerParams {
    /// `VK_FILTER_*` for magnification.
    pub mag: u32,
    /// `VK_FILTER_*` for minification (including mipmap modes 2..=5).
    pub min: u32,
    /// `VK_SAMPLER_MIPMAP_MODE_*`.
    pub mip_mode: u32,
    /// Address modes per axis (U, V, W).
    pub addr: [u32; 3],
    /// LOD bias added to computed LODs.
    pub lod_bias: f32,
    /// Minimum LOD clamp.
    pub min_lod: f32,
    /// Maximum LOD clamp (0 = no clamp beyond the texture).
    pub max_lod: f32,
    /// Border colour (RGBA floats).
    pub border: [f32; 4],
    /// Unnormalized coordinates (texel-space sampling).
    pub unnormalized: bool,
    /// Shadow-map comparison sampling (sampler compareEnable).
    pub compare_enable: bool,
    /// VkCompareOp for shadow comparison.
    pub compare_op: u32,
}

impl Default for SamplerParams {
    fn default() -> SamplerParams {
        SamplerParams {
            mag: 1,
            min: 5,
            mip_mode: 1,
            addr: [0, 0, 0],
            lod_bias: 0.0,
            min_lod: 0.0,
            max_lod: 0.0,
            border: [0.0, 0.0, 0.0, 0.0],
            unnormalized: false,
            compare_enable: false,
            compare_op: 7,
        }
    }
}

/// One world-space triangle for ray traversal (flattened at AS build time).
#[derive(Clone, Debug)]
pub struct RTri {
    pub v: [[f32; 3]; 3],
    pub prim: u32,
    pub geom: u32,
    pub opaque: bool,
    pub custom: u32,
    pub inst_id: u32,
    pub sbt: u32,
    pub mask: u32,
    pub flags: u32,
    pub o2w: [f32; 12],
    pub w2o: [f32; 12],
}

/// One world-space AABB for ray traversal.
#[derive(Clone, Debug)]
pub struct RAabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub prim: u32,
    pub geom: u32,
    pub opaque: bool,
    pub custom: u32,
    pub inst_id: u32,
    pub sbt: u32,
    pub mask: u32,
    pub flags: u32,
    pub o2w: [f32; 12],
    pub w2o: [f32; 12],
}

/// Flattened acceleration-structure geometry (BLAS local or TLAS world).
#[derive(Clone, Debug, Default)]
pub struct AccelData {
    pub tris: Vec<RTri>,
    pub aabbs: Vec<RAabb>,
}

/// One hit-group's shaders (closest/any/intersection).
#[derive(Clone)]
pub struct RtHitGroup {
    pub closest: Option<Rc<Module>>,
    pub anyhit: Option<Rc<Module>>,
    pub intersection: Option<Rc<Module>>,
}

/// Ray-tracing pipeline stage modules + parsed SBT records for OpTraceRayKHR.
#[derive(Clone)]
pub struct RtInfo {
    pub raygen: Option<Rc<Module>>,
    pub miss: Vec<Rc<Module>>,
    pub hits: Vec<RtHitGroup>,
    pub callable: Vec<Rc<Module>>,
    /// (kind, index) per pipeline group, for vkGetRayTracingShaderGroupHandlesKHR.
    pub group_handles: Vec<(u32, u32)>,
    /// Parsed SBT records: (kind, index), kind 0=raygen 1=miss 2=hit 3=callable.
    pub miss_sbt: Vec<(u32, u32)>,
    pub hit_sbt: Vec<(u32, u32)>,
    pub callable_sbt: Vec<(u32, u32)>,
}

/// Everything one invocation needs beyond the module.
#[derive(Default, Clone)]
pub struct Ctx {
    /// Input variable values, by variable id (flat scalars in the variable's pointee type).
    pub inputs: BTreeMap<u32, Vec<Scalar>>,
    /// External variable backing (uniform/push-constant/storage buffers), by variable id.
    /// Shared so compute writes are visible to the caller afterwards.
    pub externals: Rc<BTreeMap<u32, Mem>>,
    /// `gl_VertexIndex` / `gl_VertexID` value.
    pub vertex_index: u32,
    /// `gl_InstanceIndex` / `gl_InstanceID` value.
    pub instance_index: u32,
    /// `gl_PrimitiveID` value.
    pub primitive_id: u32,
    /// `gl_GlobalInvocationID` (compute).
    pub global_id: [u32; 3],
    /// `gl_LocalInvocationID` (compute).
    pub local_id: [u32; 3],
    /// `gl_WorkGroupID` (compute).
    pub workgroup_id: [u32; 3],
    /// `gl_NumWorkGroups` (compute).
    pub num_workgroups: [u32; 3],
    /// `gl_LocalInvocationIndex` (compute).
    pub local_index: u32,
    /// `gl_ViewIndex` (multiview).
    pub view_index: u32,
    /// `gl_BaseVertex`, `gl_BaseInstance`, `gl_DrawID` (shader draw parameters).
    pub base_vertex: u32,
    pub base_instance: u32,
    pub draw_index: u32,
    /// `gl_FragCoord` xyzw.
    pub frag_coord: [f32; 4],
    /// `gl_FrontFacing`.
    pub front_facing: bool,
    /// `gl_PointCoord` xy.
    pub point_coord: [f32; 2],
    /// `gl_TessCoord` uvw (tessellation evaluation stage).
    pub tess_coord: [f32; 3],
    /// `gl_InvocationID` (geometry/tessellation-control stages).
    pub invocation_id: u32,
    /// Textures by image variable id (sampled and storage images).
    pub textures: Rc<BTreeMap<u32, Rc<Texture>>>,
    /// Sampler parameters by sampler variable id.
    pub samplers: Rc<BTreeMap<u32, SamplerParams>>,
    /// Raw backing bytes for input variables (geometry/tessellation array inputs),
    /// applied after `inputs`.
    pub input_bytes: BTreeMap<u32, Vec<u8>>,
    /// Screen-space derivatives (dFdx, dFdy per component) by input variable id,
    /// computed analytically by the rasterizer from varying gradients.
    pub derivatives: BTreeMap<u32, (Vec<f32>, Vec<f32>)>,
    /// Physical storage-buffer backing by base device address (buffer_device_address).
    pub phys: Rc<BTreeMap<u64, Mem>>,
    /// Acceleration structures by variable id (flattened world-space geometry).
    pub accels: Rc<BTreeMap<u32, Rc<AccelData>>>,
    /// Ray-tracing pipeline (stages + SBT records) for OpTraceRayKHR.
    pub rt: Option<Rc<RtInfo>>,
    /// gl_LaunchId / gl_LaunchSize for ray generation invocations.
    pub launch_id: [u32; 3],
    pub launch_size: [u32; 3],
    /// Ray builtins for hit/miss/intersection invocations.
    pub ray_origin: [f32; 3],
    pub ray_dir: [f32; 3],
    pub ray_tmin: f32,
    pub ray_tmax: f32,
    pub incoming_flags: u32,
    pub instance_custom: u32,
    pub hit_kind: u32,
    pub hit_t: f32,
    pub ray_geom_index: u32,
    pub obj_ray_origin: [f32; 3],
    pub obj_ray_dir: [f32; 3],
    pub obj_to_world: [f32; 12],
    pub world_to_obj: [f32; 12],
    /// Set for intersection invocations: the AABB candidate being tested, so
    /// `OpReportIntersectionKHR` can run any-hit at report time.
    pub isect: Option<Rc<Isect>>,
}

/// Intersection-shader context: the box candidate, its hit group's any-hit
/// shader, and the ray payload any-hit reads and writes.
pub struct Isect {
    pub hit: RqHit,
    pub anyhit: Option<Rc<Module>>,
    pub payload: RefCell<Vec<u8>>,
}

/// The outcome of an invocation: every global variable's memory.
pub struct Outcome {
    /// Variable id -> backing bytes.
    pub mem: BTreeMap<u32, Mem>,
    /// Geometry-shader primitives: each `OpEndPrimitive` (or return) closes one list of
    /// emitted vertices; each emitted vertex is a snapshot of the output variables'
    /// memories as `(variable id, bytes)` pairs.
    pub emitted: Vec<Vec<Vec<(u32, u32, Vec<u8>)>>>,
    /// Accepted `OpReportIntersectionKHR` calls of an intersection invocation, in order.
    pub reports: Vec<RtReport>,
    /// `OpEmitMeshTasksEXT` launch counts captured by a task shader.
    pub mesh_launch: Option<[u32; 3]>,
    /// `OpSetMeshOutputsEXT` (vertex count, primitive count), when called.
    pub mesh_outputs: Option<(u32, u32)>,
    /// Task payload snapshot passed to `OpEmitMeshTasksEXT`, if any.
    pub mesh_payload: Option<Vec<u8>>,
}

impl Outcome {
    /// Flattened scalars of type `ty` at byte `off` of variable `var`.
    /// Clone-free variant of `read`: decodes scalars straight from the
    /// borrowed backing bytes (hot in the rasterizer's per-invocation reads).
    pub fn read_at_var(&self, m: &Module, var: u32, off: usize, ty: u32) -> SmallVals {
        match self.mem.get(&var) {
            Some(cell) => m.read_at(ty, &cell.borrow(), off),
            None => m.read_at(ty, &[], off),
        }
    }

    pub fn read(&self, m: &Module, var: u32, off: usize, ty: u32) -> SmallVals {
        let empty: &[u8] = &[];
        let bytes = self
            .mem
            .get(&var)
            .map(|m2| m2.borrow().clone())
            .unwrap_or_else(|| empty.to_vec());
        m.read_at(ty, &bytes, off)
    }
}

/// Frame id marking pointers produced by `OpImageTexelPointer` (memory lives in a texture).
const TEXEL_FRAME: u64 = u64::MAX - 1;
/// Frame id marking physical storage-buffer pointers (addresses, not variables).
const PHYS_FRAME: u64 = u64::MAX - 2;

/// One accepted `OpReportIntersectionKHR` from an intersection shader: the hit
/// distance, the user hit kind, and a snapshot of the hit-attribute variable.
#[derive(Clone, Debug)]
pub struct RtReport {
    pub t: f32,
    pub kind: u32,
    pub attrs: Option<Vec<u8>>,
}

/// One traversal hit (candidate or committed) inside a ray query.
#[derive(Clone, Debug)]
pub struct RqHit {
    pub t: f32,
    pub aabb: bool,
    pub generated: bool,
    pub prim: u32,
    pub geom: u32,
    pub custom: u32,
    pub inst_id: u32,
    pub sbt: u32,
    pub bary: [f32; 2],
    pub front: bool,
    pub opaque: bool,
    pub obj_origin: [f32; 3],
    pub obj_dir: [f32; 3],
    pub o2w: [f32; 12],
    pub w2o: [f32; 12],
    /// Procedural hits: the intersection shader's hit kind and attribute bytes.
    pub kind: u32,
    pub attrs: Option<Vec<u8>>,
}

/// Per-variable ray-query traversal state.
#[derive(Clone, Debug)]
pub struct RqState {
    pub candidates: Vec<RqHit>,
    pub idx: usize,
    pub candidate: Option<RqHit>,
    pub committed: Option<RqHit>,
    pub flags: u32,
    pub origin: [f32; 3],
    pub dir: [f32; 3],
    pub tmin: f32,
    pub tmax: f32,
}

const RAY_FLAG_TERMINATE_ON_FIRST_HIT: u32 = 0x4;
const RAY_FLAG_SKIP_CLOSEST_HIT: u32 = 0x8;
const RAY_FLAG_CULL_BACK: u32 = 0x100;
const RAY_FLAG_CULL_FRONT: u32 = 0x200;
const RAY_FLAG_CULL_OPAQUE: u32 = 0x400;
const RAY_FLAG_CULL_NO_OPAQUE: u32 = 0x800;
const RAY_FLAG_SKIP_TRIANGLES: u32 = 0x1000;
const RAY_FLAG_SKIP_AABBS: u32 = 0x2000;
const RAY_FLAG_FORCE_OPAQUE: u32 = 0x4000;
const RAY_FLAG_FORCE_NO_OPAQUE: u32 = 0x8000;
const GEOM_INST_CULL_DISABLE: u32 = 0x1;
const GEOM_INST_FORCE_NO_OPAQUE: u32 = 0x8;

pub(crate) fn xform3(m: &[f32; 12], p: [f32; 3], is_dir: bool) -> [f32; 3] {
    let w = if is_dir { 0.0 } else { 1.0 };
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3] * w,
        m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7] * w,
        m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11] * w,
    ]
}

fn ray_tri_hit(o: [f32; 3], d: [f32; 3], v: &[[f32; 3]; 3]) -> Option<(f32, [f32; 2])> {
    let e1 = [v[1][0] - v[0][0], v[1][1] - v[0][1], v[1][2] - v[0][2]];
    let e2 = [v[2][0] - v[0][0], v[2][1] - v[0][1], v[2][2] - v[0][2]];
    let pvec = [
        d[1] * e2[2] - d[2] * e2[1],
        d[2] * e2[0] - d[0] * e2[2],
        d[0] * e2[1] - d[1] * e2[0],
    ];
    let det = e1[0] * pvec[0] + e1[1] * pvec[1] + e1[2] * pvec[2];
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let tv = [o[0] - v[0][0], o[1] - v[0][1], o[2] - v[0][2]];
    let u = (tv[0] * pvec[0] + tv[1] * pvec[1] + tv[2] * pvec[2]) * inv;
    if u < 0.0 || u > 1.0 {
        return None;
    }
    let qvec = [
        tv[1] * e1[2] - tv[2] * e1[1],
        tv[2] * e1[0] - tv[0] * e1[2],
        tv[0] * e1[1] - tv[1] * e1[0],
    ];
    let vv = (d[0] * qvec[0] + d[1] * qvec[1] + d[2] * qvec[2]) * inv;
    if vv < 0.0 || u + vv > 1.0 {
        return None;
    }
    let t = (e2[0] * qvec[0] + e2[1] * qvec[1] + e2[2] * qvec[2]) * inv;
    Some((t, [u, vv]))
}

fn ray_aabb_hit(o: [f32; 3], d: [f32; 3], mn: [f32; 3], mx: [f32; 3]) -> Option<f32> {
    let mut tmin = f32::NEG_INFINITY;
    let mut tmax = f32::INFINITY;
    for i in 0..3 {
        if d[i].abs() < 1e-12 {
            if o[i] < mn[i] || o[i] > mx[i] {
                return None;
            }
        } else {
            let inv = 1.0 / d[i];
            let mut t0 = (mn[i] - o[i]) * inv;
            let mut t1 = (mx[i] - o[i]) * inv;
            if t0 > t1 {
                core::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmax < tmin {
                return None;
            }
        }
    }
    Some(tmin)
}

/// All hits of a ray against flattened geometry, sorted by t ascending.
pub fn trace_hits(
    accel: &AccelData,
    origin: [f32; 3],
    dir: [f32; 3],
    tmin: f32,
    tmax: f32,
    flags: u32,
    cull_mask: u32,
) -> Vec<RqHit> {
    let mut hits: Vec<RqHit> = Vec::new();
    if flags & RAY_FLAG_SKIP_TRIANGLES == 0 {
        for tri in &accel.tris {
            if (tri.mask & cull_mask) == 0 && tri.mask != 0 && cull_mask != 0 {
                // mask 0xFF for direct BLAS always passes nonzero cull masks.
                if tri.mask != 0xff {
                    continue;
                }
            }
            let Some((t, bary)) = ray_tri_hit(origin, dir, &tri.v) else {
                continue;
            };
            if t < tmin || t > tmax {
                continue;
            }
            let e1 = [
                tri.v[1][0] - tri.v[0][0],
                tri.v[1][1] - tri.v[0][1],
                tri.v[1][2] - tri.v[0][2],
            ];
            let e2 = [
                tri.v[2][0] - tri.v[0][0],
                tri.v[2][1] - tri.v[0][1],
                tri.v[2][2] - tri.v[0][2],
            ];
            let n = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            let front = (n[0] * dir[0] + n[1] * dir[1] + n[2] * dir[2]) < 0.0;
            if tri.flags & GEOM_INST_CULL_DISABLE == 0 {
                if flags & RAY_FLAG_CULL_BACK != 0 && front {
                    continue;
                }
                if flags & RAY_FLAG_CULL_FRONT != 0 && !front {
                    continue;
                }
            }
            let opaque = if flags & RAY_FLAG_FORCE_OPAQUE != 0 {
                true
            } else if flags & RAY_FLAG_FORCE_NO_OPAQUE != 0 {
                false
            } else {
                tri.opaque && tri.flags & GEOM_INST_FORCE_NO_OPAQUE == 0
            };
            if flags & RAY_FLAG_CULL_OPAQUE != 0 && opaque {
                continue;
            }
            if flags & RAY_FLAG_CULL_NO_OPAQUE != 0 && !opaque {
                continue;
            }
            let hp = [
                origin[0] + dir[0] * t,
                origin[1] + dir[1] * t,
                origin[2] + dir[2] * t,
            ];
            hits.push(RqHit {
                t,
                aabb: false,
                generated: false,
                prim: tri.prim,
                geom: tri.geom,
                custom: tri.custom,
                inst_id: tri.inst_id,
                sbt: tri.sbt,
                bary,
                front,
                opaque,
                obj_origin: xform3(&tri.w2o, origin, false),
                obj_dir: xform3(&tri.w2o, dir, true),
                o2w: tri.o2w,
                w2o: tri.w2o,
                kind: 0,
                attrs: None,
            });
            let _ = hp;
        }
    }
    if flags & RAY_FLAG_SKIP_AABBS == 0 {
        for ab in &accel.aabbs {
            if ab.mask != 0xff && (ab.mask & cull_mask) == 0 {
                continue;
            }
            let Some(t) = ray_aabb_hit(origin, dir, ab.min, ab.max) else {
                continue;
            };
            if t < tmin || t > tmax {
                continue;
            }
            let opaque = if flags & RAY_FLAG_FORCE_OPAQUE != 0 {
                true
            } else if flags & RAY_FLAG_FORCE_NO_OPAQUE != 0 {
                false
            } else {
                ab.opaque && ab.flags & GEOM_INST_FORCE_NO_OPAQUE == 0
            };
            hits.push(RqHit {
                t,
                aabb: true,
                generated: false,
                prim: ab.prim,
                geom: ab.geom,
                custom: ab.custom,
                inst_id: ab.inst_id,
                sbt: ab.sbt,
                bary: [0.0, 0.0],
                front: true,
                opaque,
                obj_origin: xform3(&ab.w2o, origin, false),
                obj_dir: xform3(&ab.w2o, dir, true),
                o2w: ab.o2w,
                w2o: ab.w2o,
                kind: 0,
                attrs: None,
            });
        }
    }
    hits.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(core::cmp::Ordering::Equal));
    hits
}

struct Env<'a> {
    m: &'a Module,
    globals: Vec<Option<Mem>>,
    discarded: bool,
    textures: Rc<BTreeMap<u32, Rc<Texture>>>,
    samplers: Rc<BTreeMap<u32, SamplerParams>>,
    deriv_src: Rc<BTreeMap<u32, (Vec<f32>, Vec<f32>)>>,
    phys: Rc<BTreeMap<u64, Mem>>,
    accels: Rc<BTreeMap<u32, Rc<AccelData>>>,
    rt: Option<Rc<RtInfo>>,
    template: Ctx,
    rayqueries: BTreeMap<(u64, u32), RqState>,
    reports: Vec<RtReport>,
    last_op: u32,
    mesh_launch: Option<[u32; 3]>,
    mesh_outputs: Option<(u32, u32)>,
    mesh_payload: Option<Vec<u8>>,
    emitted: Vec<Vec<Vec<(u32, u32, Vec<u8>)>>>,
    cur_emit: Vec<Vec<(u32, u32, Vec<u8>)>>,
    last_arr_idx: BTreeMap<u32, usize>,
    /// Pointer values stored into variables, keyed by (frame, variable): memory only
    /// holds bytes, so pointer identity (e.g. physical storage pointers) lives here.
    ptr_vars: BTreeMap<(u64, u32), Ptr>,
    /// Module-wide SSA register file indexed by value id (grown on demand).
    /// Activations record the ids they wrote and clear them on return;
    /// global-variable pointer slots are seeded per call and never cleared.
    regs: Vec<Option<Val>>,
    steps: u32,
    depth: u32,
    next_frame: u64,
}

struct Activation {
    frame: u64,
    /// Register ids written by this activation (cleared from Env.regs on return).
    written: Vec<u32>,
    locals: Vec<(u32, Mem)>,
    /// Per-register screen-space derivatives (dFdx, dFdy) aligned with the value's
    /// components, for registers derived from fragment inputs by affine ops.
    derivs: BTreeMap<u32, (Vec<f32>, Vec<f32>)>,
}

impl<'a> Env<'a> {
    fn resolve_phys(&self, addr: u64) -> Option<(Mem, usize)> {
        let mut best: Option<(u64, Mem)> = None;
        for (base, cell) in self.phys.iter() {
            if *base <= addr && best.as_ref().map_or(true, |(b, _)| *base > *b) {
                best = Some((*base, cell.clone()));
            }
        }
        let (base, cell) = best?;
        let rel = (addr - base) as usize;
        if rel < cell.borrow().len() {
            Some((cell, rel))
        } else {
            None
        }
    }

    fn set_reg(&mut self, id: u32, v: Val) {
        let i = id as usize;
        if self.regs.len() <= i {
            self.regs.resize(i + 1, None);
        }
        self.regs[i] = Some(v);
    }

    fn mem_for(&mut self, acts: &[Activation], ptr: &Ptr) -> Option<Mem> {
        if ptr.frame == PHYS_FRAME {
            return self.resolve_phys(ptr.off as u64).map(|(m, _)| m);
        }
        if ptr.frame == TEXEL_FRAME {
            return self.textures.get(&ptr.var).map(|t| t.data.clone());
        }
        if ptr.frame == 0 {
            return self
                .globals
                .get(ptr.var as usize)
                .and_then(|o| o.as_ref())
                .cloned();
        }
        acts.iter()
            .rev()
            .find(|a| a.frame == ptr.frame)
            .and_then(|a| {
                a.locals
                    .iter()
                    .find(|(k, _)| *k == ptr.var)
                    .map(|(_, v)| v.clone())
            })
    }
}

/// Runs the entry point for `model` once. `Err(())` = unsupported opcode/shape (caller falls back).
/// `Ok(true)` = discarded (`OpKill`), `Ok(false)` = completed.
/// Reusable per-draw execution scratch: register file storage and global
/// variable backing buffers, retained across invocations of one draw/dispatch
/// so per-invocation setup doesn't reallocate them.
#[derive(Default)]
pub struct Scratch {
    regs: Vec<Option<Val>>,
    buffers: Vec<Option<Mem>>,
}

pub fn run(m: &Module, model: u32, ctx: Ctx) -> Result<(Outcome, bool), ()> {
    run_inner(m, model, ctx, None)
}

/// Like `run`, but reuses `scratch` allocations across invocations.
pub fn run_reuse(
    m: &Module,
    model: u32,
    ctx: Ctx,
    scratch: &mut Scratch,
) -> Result<(Outcome, bool), ()> {
    run_inner(m, model, ctx, Some(scratch))
}

fn run_inner(
    m: &Module,
    model: u32,
    mut ctx: Ctx,
    mut scratch: Option<&mut Scratch>,
) -> Result<(Outcome, bool), ()> {
    let entry = m.entry(model).ok_or(())?;
    let regs0 = match scratch.as_deref_mut() {
        Some(sc) => core::mem::take(&mut sc.regs),
        None => Vec::new(),
    };
    // Move (don't clone) the per-invocation maps into Env; the remaining ctx
    // becomes the template after seeding below.
    let mut env = Env {
        m,
        globals: Vec::new(),
        discarded: false,
        textures: ctx.textures.clone(),
        samplers: ctx.samplers.clone(),
        deriv_src: Rc::new(ctx.derivatives.clone()),
        phys: ctx.phys.clone(),
        accels: ctx.accels.clone(),
        rt: ctx.rt.clone(),
        template: Ctx::default(),
        rayqueries: BTreeMap::new(),
        reports: Vec::new(),
        last_op: 0,
        mesh_launch: None,
        mesh_outputs: None,
        mesh_payload: None,
        emitted: Vec::new(),
        cur_emit: Vec::new(),
        last_arr_idx: BTreeMap::new(),
        ptr_vars: BTreeMap::new(),
        steps: 0,
        depth: 0,
        next_frame: 1,
        regs: regs0,
    };
    if scratch.is_some() {
        // Reused register slots hold the previous module's values; clear this
        // module's constant ids so stale values can't shadow its constants
        // (ids are only unique within a module).
        for id in m.consts.keys() {
            if let Some(slot) = env.regs.get_mut(*id as usize) {
                *slot = None;
            }
        }
    }
    let mut own_ids: Vec<u32> = Vec::new();
    // Initialise globals: externally supplied backing wins, then declared inputs and built-ins.
    for (&var, info) in &m.vars {
        let need = m.size_of(info.pointee).max(4);
        let (mem, from_reuse) = match ctx.externals.get(&var) {
            Some(e) => (e.clone(), false),
            None => {
                let taken = match scratch.as_deref_mut() {
                    Some(sc) => {
                        if sc.buffers.len() <= var as usize {
                            sc.buffers.resize(var as usize + 1, None);
                        }
                        sc.buffers[var as usize].take()
                    }
                    None => None,
                };
                match taken {
                    Some(cell) => {
                        {
                            let mut b = cell.borrow_mut();
                            b.clear();
                            b.resize(need, 0);
                        }
                        (cell, true)
                    }
                    None => (Rc::new(RefCell::new(alloc::vec![0u8; need])), true),
                }
            }
        };
        if from_reuse {
            own_ids.push(var);
        }
        {
            let mut b = mem.borrow_mut();
            if let Some(vals) = ctx.inputs.get(&var) {
                m.write_at(info.pointee, &mut b, 0, vals);
            }
            if let Some(raw) = ctx.input_bytes.get(&var) {
                if b.len() < raw.len() {
                    b.resize(raw.len(), 0);
                }
                b[..raw.len()].copy_from_slice(raw);
            }
            fill_builtins(m, &ctx, var, info.pointee, 0, &mut b);
        }
        if env.globals.len() <= var as usize {
            env.globals.resize(var as usize + 1, None);
        }
        env.globals[var as usize] = Some(mem);
    }
    env.template = ctx;
    let mut acts: Vec<Activation> = Vec::new();
    let exec_res = exec(&mut env, &mut acts, entry.func, &[], 0);
    let discarded = env.discarded;
    if !env.cur_emit.is_empty() {
        env.emitted.push(core::mem::take(&mut env.cur_emit));
    }
    let mut outcome_mem = BTreeMap::new();
    for (var, slot) in env.globals.iter().enumerate() {
        if let Some(cell) = slot {
            outcome_mem.insert(var as u32, cell.clone());
        }
    }
    if let Some(sc) = scratch.as_deref_mut() {
        sc.regs = core::mem::take(&mut env.regs);
        for v in own_ids {
            if let Some(cell) = env.globals.get_mut(v as usize).and_then(|o| o.take()) {
                if sc.buffers.len() <= v as usize {
                    sc.buffers.resize(v as usize + 1, None);
                }
                sc.buffers[v as usize] = Some(cell);
            }
        }
    }
    exec_res?;
    Ok((
        Outcome {
            mem: outcome_mem,
            emitted: core::mem::take(&mut env.emitted),
            reports: core::mem::take(&mut env.reports),
            mesh_launch: env.mesh_launch.take(),
            mesh_outputs: env.mesh_outputs.take(),
            mesh_payload: env.mesh_payload.take(),
        },
        discarded,
    ))
}

fn mat_cols(m: &[f32; 12]) -> Vec<Scalar> {
    // Stored row-major 3x4; SPIR-V matrices are column-major sequences of columns.
    let mut out = Vec::with_capacity(12);
    for c in 0..4 {
        for r in 0..3 {
            out.push(Scalar::F(m[r * 4 + c]));
        }
    }
    out
}

fn builtin_values(ctx: &Ctx, builtin: u32, ty: u32, m: &Module) -> Option<SmallVals> {
    let n = m.scalar_count(ty);
    let f = |xs: &[f32]| xs.iter().map(|v| Scalar::F(*v)).collect::<SmallVals>();
    let u = |xs: &[u32]| {
        xs.iter()
            .map(|v| Scalar::U(u64::from(*v)))
            .collect::<SmallVals>()
    };
    let v = match builtin {
        42 => u(&[ctx.vertex_index]),   // VertexIndex
        5 => u(&[ctx.vertex_index]),    // VertexId
        43 => u(&[ctx.instance_index]), // InstanceIndex
        4440 => u(&[ctx.view_index]),   // ViewIndex
        4424 => u(&[ctx.base_vertex]),   // BaseVertex
        4425 => u(&[ctx.base_instance]), // BaseInstance
        4426 => u(&[ctx.draw_index]),    // DrawIndex
        6 => u(&[ctx.instance_index]),  // InstanceId
        7 => u(&[ctx.primitive_id]),    // PrimitiveId
        15 => f(&ctx.frag_coord),       // FragCoord
        16 => f(&[ctx.point_coord[0], ctx.point_coord[1], 0.0, 0.0]),
        17 => SmallVals::from_slice(&[Scalar::U(if ctx.front_facing { 1 } else { 0 })]),
        24 => u(&ctx.num_workgroups),
        26 => u(&ctx.workgroup_id),
        27 => u(&ctx.local_id),
        28 => u(&ctx.global_id),
        29 => u(&[ctx.local_index]),
        13 => f(&[ctx.tess_coord[0], ctx.tess_coord[1], ctx.tess_coord[2]]), // TessCoord
        8 => u(&[ctx.invocation_id]),                                        // InvocationId
        25 => u(&[0, 0, 0]),
        5319 => u(&ctx.launch_id),
        5320 => u(&ctx.launch_size),
        5321 => f(&ctx.ray_origin),
        5322 => f(&ctx.ray_dir),
        5323 => f(&ctx.obj_ray_origin),
        5324 => f(&ctx.obj_ray_dir),
        5325 => SmallVals::from_slice(&[Scalar::F(ctx.ray_tmin)]),
        5326 => SmallVals::from_slice(&[Scalar::F(ctx.ray_tmax)]),
        5327 => SmallVals::from_slice(&[Scalar::I(i64::from(ctx.instance_custom as i32))]),
        5330 => mat_cols(&ctx.obj_to_world).into(),
        5331 => mat_cols(&ctx.world_to_obj).into(),
        5332 => SmallVals::from_slice(&[Scalar::F(ctx.hit_t)]),
        5333 => u(&[ctx.hit_kind]),
        5351 => u(&[ctx.incoming_flags]),
        5352 => u(&[ctx.ray_geom_index]),
        _ => return None,
    };
    let mut out = v;
    out.resize(n.max(1), Scalar::U(0));
    out.truncate(n.max(1));
    Some(out)
}

fn fill_builtins(m: &Module, ctx: &Ctx, var: u32, ty: u32, off: usize, mem: &mut Vec<u8>) {
    if let Some(bi) = m.builtin(var) {
        if let Some(vals) = builtin_values(ctx, bi, ty, m) {
            m.write_at(ty, mem, off, &vals);
        }
        return;
    }
    if let Some(Type::Struct(ms)) = m.types.get(&ty).cloned() {
        for (i, mt) in ms.iter().enumerate() {
            if let Some(bi) = m.member_decor_of(ty, i as u32, DEC_BUILTIN) {
                if let Some(vals) = builtin_values(ctx, bi, *mt, m) {
                    m.write_at(*mt, mem, off + m.struct_member_offset(ty, i as u32), &vals);
                }
            }
        }
    }
}

fn exec(
    env: &mut Env,
    acts: &mut Vec<Activation>,
    func_id: u32,
    args: &[Val],
    _model: u32,
) -> Result<Option<Val>, ()> {
    let fun = env.m.funcs.get(&func_id).cloned().ok_or(())?;
    if env.depth > 24 {
        return Err(());
    }
    env.depth += 1;
    let frame = env.next_frame;
    env.next_frame += 1;
    let mut act = Activation {
        frame,
        written: Vec::new(),
        locals: Vec::new(),
        derivs: BTreeMap::new(),
    };
    // Parameters are bound here; constants are resolved lazily from the module in `get!`.
    // Global variables are pre-seeded as frame-0 pointers so loads/stores resolve.
    for (&var, info) in env.m.vars() {
        env.set_reg(
            var,
            Val {
                ty: info.ptr_ty,
                v: SmallVals::new(),
                ptr: Some(Ptr {
                    var,
                    frame: 0,
                    off: 0,
                    elem: info.pointee,
                }),
            },
        );
        if let Some(d) = env.deriv_src.get(&var) {
            act.derivs.insert(var, d.clone());
        }
    }
    let mut arg_iter = args.iter();
    for &id in &fun.params {
        let a = arg_iter.next().cloned().ok_or(())?;
        env.set_reg(id, a);
        act.written.push(id);
    }
    acts.push(act);
    let result = exec_body(env, acts, &fun);
    if let Some(done) = acts.pop() {
        for id in done.written {
            if let Some(slot) = env.regs.get_mut(id as usize) {
                *slot = None;
            }
        }
    }
    env.depth -= 1;
    result
}

fn exec_body(env: &mut Env, acts: &mut Vec<Activation>, fun: &Function) -> Result<Option<Val>, ()> {
    let mut pc = 0usize;
    let mut cur_label = 0u32;
    // Returns via a Discard sentinel handled by run(): OpKill sets a flag in regs frame 0 var -1.
    while pc < fun.instrs.len() {
        env.steps = env.steps.saturating_add(1);
        if env.steps > 2_000_000 {
            return Err(());
        }
        let opcode = fun.instrs[pc].op;
        env.last_op = opcode;
        pc += 1;
        let o: &[u32] = &fun.instrs[pc - 1].ops;
        let ikind = fun.instrs[pc - 1].kind;
        let ichain = fun.instrs[pc - 1].chain;
        macro_rules! put {
            ($id:expr, $val:expr) => {{
                let id = $id;
                let v = $val;
                env.set_reg(id, v);
                acts.last_mut().ok_or(())?.written.push(id);
            }};
        }
        macro_rules! putd {
            ($id:expr, $val:expr) => {
                acts.last_mut().ok_or(())?.derivs.insert($id, $val)
            };
        }
        macro_rules! getd {
            ($id:expr) => {
                acts.last().ok_or(())?.derivs.get(&$id).cloned()
            };
        }
        macro_rules! get {
            ($id:expr) => {{
                acts.last().ok_or(())?;
                env.regs
                    .get($id as usize)
                    .and_then(|o| o.as_ref())
                    .cloned()
                    .or_else(|| env.m.consts.get(&$id).cloned())
                    .ok_or(())
            }};
        }
        match opcode {
            248 => {
                // OpLabel
                let lab = o[0];
                // Resolve any Phis at this label using the predecessor.
                let prev = cur_label;
                let mut k = pc;
                while k < fun.instrs.len() && fun.instrs[k].op == 245 {
                    let phi = &fun.instrs[k];
                    let id = phi.ops[1];
                    let mut chosen: Option<Val> = None;
                    let mut j = 2;
                    while j + 1 < phi.ops.len() {
                        if phi.ops[j + 1] == prev {
                            chosen = env
                                .regs
                                .get(phi.ops[j] as usize)
                                .and_then(|o| o.as_ref())
                                .cloned()
                                .or_else(|| env.m.consts.get(&phi.ops[j]).cloned());
                        }
                        j += 2;
                    }
                    if let Some(v) = chosen {
                        put!(id, v);
                    }
                    k += 1;
                }
                cur_label = lab;
            }
            249 => {
                let t = fun.instrs[pc - 1].branch.0;
                if t != u32::MAX {
                    pc = t as usize;
                } else {
                    jump(fun, &mut pc, o[0], &mut cur_label)?;
                }
            }
            250 => {
                // OpBranchConditional cond true false [weights]
                let c = get!(o[0])?;
                let br = fun.instrs[pc - 1].branch;
                let t = if c.v.first().map_or(false, |s| s.truthy()) {
                    br.0
                } else {
                    br.1
                };
                if t != u32::MAX {
                    pc = t as usize;
                } else {
                    let lab = if c.v.first().map_or(false, |s| s.truthy()) {
                        o[1]
                    } else {
                        o[2]
                    };
                    jump(fun, &mut pc, lab, &mut cur_label)?;
                }
            }
            251 => {
                // OpSwitch selector default (literal, id)...
                let sel = get!(o[0])?.v.first().map_or(0, |s| s.u());
                let mut target = o[1];
                let mut j = 2;
                while j + 1 < o.len() {
                    if u64::from(o[j]) == sel {
                        target = o[j + 1];
                        break;
                    }
                    j += 2;
                }
                jump(fun, &mut pc, target, &mut cur_label)?;
            }
            224 | 225 => {
                // OpControlBarrier / OpMemoryBarrier: sequential execution already
                // orders workgroup threads (shared memory is genuinely shared, see
                // vk_build_externals), so these are no-ops here.
            }
            228 => {
                // OpAtomicStore ptr scope semantics value (no result)
                let ptr = get!(o[0])?.ptr.ok_or(())?;
                let val = get!(o[3])?;
                let (cell, off) = if ptr.frame == PHYS_FRAME {
                    env.resolve_phys(ptr.off as u64).ok_or(())?
                } else {
                    (env.mem_for(acts, &ptr).ok_or(())?, ptr.off)
                };
                let newv = val.v.first().copied().unwrap_or(Scalar::U(0));
                env.m
                    .write_at(ptr.elem, &mut cell.borrow_mut(), off, &[newv]);
            }
            227 | 229..=242 | 318 => {
                // OpAtomicLoad/Exchange/CompareExchange/IIncrement/IDecrement/
                // IAdd/ISub/SMin/UMin/SMax/UMax/And/Or/Xor/FlagTestAndSet:
                // result = previous value at ptr (sequential semantics).
                let ptr = get!(o[2])?.ptr.ok_or(())?;
                let (cell, off) = if ptr.frame == PHYS_FRAME {
                    env.resolve_phys(ptr.off as u64).ok_or(())?
                } else {
                    (env.mem_for(acts, &ptr).ok_or(())?, ptr.off)
                };
                let old = {
                    let b = cell.borrow();
                    env.m
                        .read_at(ptr.elem, &b, off)
                        .first()
                        .copied()
                        .unwrap_or(Scalar::U(0))
                };
                let operand = |i: usize| -> Scalar {
                    env.regs
                        .get(o[i] as usize)
                        .and_then(|x| x.as_ref())
                        .and_then(|v| v.v.first().copied())
                        .or_else(|| env.m.consts.get(&o[i]).and_then(|v| v.v.first().copied()))
                        .unwrap_or(Scalar::U(0))
                };
                let newv = match opcode {
                    227 => old,
                    229 => operand(5),
                    230 | 231 => {
                        if old.u() == operand(6).u() {
                            operand(7)
                        } else {
                            old
                        }
                    }
                    232 => match old {
                        Scalar::I(x) => Scalar::I(x.wrapping_add(1)),
                        Scalar::F(x) => Scalar::F(x + 1.0),
                        _ => Scalar::U(old.u().wrapping_add(1)),
                    },
                    233 => match old {
                        Scalar::I(x) => Scalar::I(x.wrapping_sub(1)),
                        Scalar::F(x) => Scalar::F(x - 1.0),
                        _ => Scalar::U(old.u().wrapping_sub(1)),
                    },
                    318 => Scalar::U(1),
                    _ => {
                        let v = operand(5);
                        match old {
                            Scalar::I(x) => Scalar::I(match opcode {
                                234 => x.wrapping_add(v.i()),
                                235 => x.wrapping_sub(v.i()),
                                236 => x.min(v.i()),
                                238 => x.max(v.i()),
                                240 => x & v.i(),
                                241 => x | v.i(),
                                _ => x ^ v.i(),
                            }),
                            Scalar::F(x) => Scalar::F(match opcode {
                                234 => x + v.f(),
                                235 => x - v.f(),
                                _ => x,
                            }),
                            _ => Scalar::U(match opcode {
                                234 => old.u().wrapping_add(v.u()),
                                235 => old.u().wrapping_sub(v.u()),
                                236 => (old.u() as i64).min(v.u() as i64) as u64,
                                237 => old.u().min(v.u()),
                                238 => (old.u() as i64).max(v.u() as i64) as u64,
                                239 => old.u().max(v.u()),
                                240 => old.u() & v.u(),
                                241 => old.u() | v.u(),
                                _ => old.u() ^ v.u(),
                            }),
                        }
                    }
                };
                if opcode != 227 {
                    env.m
                        .write_at(ptr.elem, &mut cell.borrow_mut(), off, &[newv]);
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[old]),
                        ptr: None
                    }
                );
            }
            319 => {
                // OpAtomicFlagClear ptr scope semantics: store 0, no result.
                let ptr = get!(o[0])?.ptr.ok_or(())?;
                let (cell, off) = if ptr.frame == PHYS_FRAME {
                    env.resolve_phys(ptr.off as u64).ok_or(())?
                } else {
                    (env.mem_for(acts, &ptr).ok_or(())?, ptr.off)
                };
                env.m
                    .write_at(ptr.elem, &mut cell.borrow_mut(), off, &[Scalar::U(0)]);
            }
            253 => return Ok(None),
            254 => {
                let v = get!(o[0])?;
                return Ok(Some(v));
            }
            252 => {
                // OpKill: mark discard by returning a special zero-width value at top level;
                // nested execution treats it as completion - run() checks env flag via steps trick:
                // we encode discard as regs[0] in this activation is not visible outside, so use
                // a global-var side channel: variable 0xFFFF_FFFE frame 0 - created lazily below.
                let frame = acts.last().ok_or(())?.frame;
                let _ = frame;
                env.discarded = true;
                return Ok(None);
            }
            4416 => {
                // OpTerminateInvocation: same observable effect as OpKill.
                env.discarded = true;
                return Ok(None);
            }
            5380 => {
                // OpDemoteToHelperInvocation: the fragment's outputs are dropped,
                // but it keeps executing (derivatives stay defined).
                env.discarded = true;
            }
            5381 => {
                // OpIsHelperInvocationEXT type id
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U(env.discarded as u64)]),
                        ptr: None
                    }
                );
            }
            255 => return Err(()),
            246 | 247 | 54 | 55 | 56 | 8 | 3 | 5 | 6 | 10 | 17 | 14 | 0 => {}
            59 => {
                // OpVariable local: type id result storage [init]
                let ty = o[0];
                let id = o[1];
                let pointee = env.m.pointee(ty).ok_or(())?;
                let size = env.m.size_of(pointee).max(4);
                let mem: Mem = Rc::new(RefCell::new(alloc::vec![0u8; size]));
                if o.len() > 3 {
                    if let Ok(init) = get!(o[3]) {
                        let vals = init.v.clone();
                        env.m.write_at(pointee, &mut mem.borrow_mut(), 0, &vals);
                    }
                }
                let frame = acts.last().ok_or(())?.frame;
                {
                    let locals = &mut acts.last_mut().ok_or(())?.locals;
                    if let Some(e) = locals.iter_mut().find(|(k, _)| *k == id) {
                        e.1 = mem;
                    } else {
                        locals.push((id, mem));
                    }
                }
                put!(
                    id,
                    Val {
                        ty,
                        v: SmallVals::new(),
                        ptr: Some(Ptr {
                            var: id,
                            frame,
                            off: 0,
                            elem: pointee
                        })
                    }
                );
            }
            61 => {
                // OpLoad result-type result-id pointer [memory access]
                let p = get!(o[2])?;
                let ptr = p.ptr.ok_or(())?;
                if ikind == 1 {
                    if let Some(inner) = env.ptr_vars.get(&(ptr.frame, ptr.var)).copied() {
                        put!(
                            o[1],
                            Val {
                                ty: o[0],
                                v: SmallVals::new(),
                                ptr: Some(inner)
                            }
                        );
                        continue;
                    }
                    if ptr.frame == PHYS_FRAME {
                        // Loading a physical pointer variable we did not store through
                        // this interpreter: treat the loaded scalar bytes as the address.
                        let (cell, rel) = env.resolve_phys(ptr.off as u64).ok_or(())?;
                        let addr = {
                            let bytes = cell.borrow();
                            env.m.read_at(o[0], &bytes, rel)
                        }
                        .first()
                        .map_or(0, |s| s.u());
                        let elem = env.m.pointee(o[0]).unwrap_or(o[0]);
                        put!(
                            o[1],
                            Val {
                                ty: o[0],
                                v: SmallVals::new(),
                                ptr: Some(Ptr {
                                    var: 0,
                                    frame: PHYS_FRAME,
                                    off: addr as usize,
                                    elem,
                                })
                            }
                        );
                        continue;
                    }
                }
                // Image/sampler loads carry the variable id as an opaque value.
                let opaque = matches!(
                    env.m.types.get(&ptr.elem),
                    Some(Type::Image { .. })
                        | Some(Type::Sampler)
                        | Some(Type::SampledImage { .. })
                        | Some(Type::AccelerationStructure)
                );
                if opaque && ptr.frame == 0 {
                    put!(
                        o[1],
                        Val {
                            ty: o[0],
                            v: SmallVals::from_slice(&[Scalar::U(u64::from(ptr.var))]),
                            ptr: None
                        }
                    );
                } else if ptr.frame == PHYS_FRAME {
                    let (cell, rel) = env.resolve_phys(ptr.off as u64).ok_or(())?;
                    let v = {
                        let bytes = cell.borrow();
                        env.m.read_at(o[0], &bytes, rel)
                    };
                    put!(
                        o[1],
                        Val {
                            ty: o[0],
                            v,
                            ptr: None
                        }
                    );
                } else if ptr.frame == TEXEL_FRAME {
                    let tex = env.textures.get(&ptr.var).ok_or(())?.clone();
                    let vals = texel_decode(&tex.data.borrow(), ptr.off, tex.format);
                    let v: Vec<Scalar> = vals
                        .iter()
                        .map(|s| convert_scalar(*s, elem_kind(env.m, o[0])))
                        .collect();
                    put!(
                        o[1],
                        Val {
                            ty: o[0],
                            v: v.into(),
                            ptr: None
                        }
                    );
                } else {
                    let mem = env.mem_for(acts, &ptr).ok_or(())?;
                    let v = {
                        let bytes = mem.borrow();
                        env.m.read_at(o[0], &bytes, ptr.off)
                    };
                    let ncomp = v.len();
                    put!(
                        o[1],
                        Val {
                            ty: o[0],
                            v,
                            ptr: None
                        }
                    );
                    if ptr.frame == 0 {
                        if let Some((dx, dy)) = getd!(ptr.var) {
                            let soff = ptr.off / 4;
                            let slice = |xs: &[f32]| -> Vec<f32> {
                                let mut out: Vec<f32> =
                                    xs.iter().skip(soff).take(ncomp).copied().collect();
                                out.resize(ncomp, 0.0);
                                out
                            };
                            putd!(o[1], (slice(&dx), slice(&dy)));
                        }
                    }
                }
            }
            62 => {
                // OpStore ptr object [memory access]
                let p = get!(o[0])?;
                let ptr = p.ptr.ok_or(())?;
                let val = get!(o[1])?;
                if let Some(inner) = val.ptr {
                    env.ptr_vars.insert((ptr.frame, ptr.var), inner);
                }
                if ptr.frame == PHYS_FRAME {
                    let (cell, rel) = env.resolve_phys(ptr.off as u64).ok_or(())?;
                    let mut b = cell.borrow_mut();
                    if b.len() < rel + env.m.size_of(ptr.elem) {
                        b.resize(rel + env.m.size_of(ptr.elem), 0);
                    }
                    env.m.write_at(ptr.elem, &mut b, rel, &val.v);
                } else if ptr.frame == TEXEL_FRAME {
                    let tex = env.textures.get(&ptr.var).ok_or(())?.clone();
                    let mut b = tex.data.borrow_mut();
                    texel_encode(tex.format, &val.v, &mut b, ptr.off);
                } else {
                    let mem = env.mem_for(acts, &ptr).ok_or(())?;
                    let mut b = mem.borrow_mut();
                    env.m.write_at(ptr.elem, &mut b, ptr.off, &val.v);
                    drop(b);
                    if ptr.frame == 0 {
                        if let Some(info) = env.m.vars().get(&ptr.var) {
                            if env.m.array_elem(info.pointee).is_some() {
                                let stride = env.m.array_stride_of(info.pointee).max(1);
                                let idx = ptr.off / stride;
                                env.last_arr_idx.insert(ptr.var, idx);
                            }
                        }
                    }
                }
            }
            63 => {
                // OpCopyMemory target source
                let t = get!(o[0])?.ptr.ok_or(())?;
                let sp = get!(o[1])?.ptr.ok_or(())?;
                let (tm, toff) = if t.frame == PHYS_FRAME {
                    env.resolve_phys(t.off as u64).ok_or(())?
                } else {
                    (env.mem_for(acts, &t).ok_or(())?, t.off)
                };
                let (sm, soff) = if sp.frame == PHYS_FRAME {
                    env.resolve_phys(sp.off as u64).ok_or(())?
                } else {
                    (env.mem_for(acts, &sp).ok_or(())?, sp.off)
                };
                let bytes = sm.borrow().clone();
                let mut tb = tm.borrow_mut();
                let n = env.m.size_of(t.elem);
                if tb.len() < toff + n {
                    tb.resize(toff + n, 0);
                }
                let avail = bytes.len().saturating_sub(soff);
                let n = n.min(avail);
                tb[toff..toff + n].copy_from_slice(&bytes[soff..soff + n]);
            }
            65 | 66 | 67 | 70 => {
                // Access chains: type id result base indices...
                let ty = o[0];
                let id = o[1];
                let base = get!(o[2])?.ptr.ok_or(())?;
                let mut ptr = base;
                let mut elem_ty = env.m.pointee(ty).unwrap_or(base.elem);
                let mut cur_ty = base.elem;
                let mut start = 3usize;
                if opcode == 67 || opcode == 70 {
                    // OpPtrAccessChain: Element is a type-scaled offset, then indices.
                    let e = get!(o[3])?.v.first().map_or(0, |s| s.i());
                    ptr.off = (ptr.off as i64 + e * env.m.size_of(cur_ty) as i64).max(0) as usize;
                    start = 4;
                }
                if let Some((coff, cty, ety, nc)) = ichain {
                    ptr.off += coff;
                    cur_ty = cty;
                    elem_ty = ety;
                    start += nc;
                }
                for idx_i in start..o.len() {
                    let idx = get!(o[idx_i])?.v.first().map_or(0, |s| s.i());
                    let (noff, nty) = offset_index(env.m, cur_ty, idx, ptr.off).ok_or(())?;
                    ptr.off = noff;
                    cur_ty = nty;
                }
                ptr.elem = elem_ty;
                put!(
                    id,
                    Val {
                        ty,
                        v: SmallVals::new(),
                        ptr: Some(ptr)
                    }
                );
            }
            68 => {
                // OpArrayLength type id structure array-member(literal)
                let p = get!(o[2])?.ptr.ok_or(())?;
                let mem = env.mem_for(acts, &p).ok_or(())?;
                let b = mem.borrow();
                let member_off = env.m.struct_member_offset(p.elem, o[3]);
                let mty = match env.m.types.get(&p.elem) {
                    Some(Type::Struct(ms)) => ms.get(o[3] as usize).copied().unwrap_or(0),
                    _ => 0,
                };
                let elem = match env.m.types.get(&mty) {
                    Some(Type::RuntimeArray { elem }) => *elem,
                    _ => 0,
                };
                let stride = env.m.array_stride(elem, Some(mty)).max(1);
                let avail = b.len().saturating_sub(p.off + member_off);
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U((avail / stride) as u64)]),
                        ptr: None
                    }
                );
            }
            57 => {
                // OpFunctionCall type id function args...
                let callee = o[2];
                let mut args = Vec::new();
                for i in 3..o.len() {
                    args.push(get!(o[i])?);
                }
                // Drain current activation regs that callee would clobber is unnecessary:
                // SSA ids are module-unique, and recursion depth is capped.
                match exec(env, acts, callee, &args, 0)? {
                    Some(v) => {
                        put!(o[1], v);
                    }
                    None => {
                        put!(
                            o[1],
                            Val {
                                ty: o[0],
                                v: SmallVals::new(),
                                ptr: None
                            }
                        );
                    }
                }
            }
            83 => {
                // OpCopyObject
                let v = get!(o[2])?;
                let d = getd!(o[2]);
                put!(o[1], v);
                if let Some(d) = d {
                    putd!(o[1], d);
                }
            }
            80 => {
                // OpCompositeConstruct type id constituents...
                let mut v = Vec::new();
                let mut ddx: Vec<f32> = Vec::new();
                let mut ddy: Vec<f32> = Vec::new();
                let mut any_d = false;
                for i in 2..o.len() {
                    let cv = get!(o[i])?;
                    v.extend(cv.v.iter().copied());
                    match getd!(o[i]) {
                        Some((x, y)) => {
                            any_d = true;
                            ddx.extend(x.iter().copied());
                            ddy.extend(y.iter().copied());
                        }
                        None => {
                            ddx.resize(ddx.len() + cv.v.len(), 0.0);
                            ddy.resize(ddy.len() + cv.v.len(), 0.0);
                        }
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None
                    }
                );
                if any_d {
                    putd!(o[1], (ddx, ddy));
                }
            }
            81 => {
                // OpCompositeExtract type id composite literals...
                let src = get!(o[2])?;
                let idxs: Vec<usize> = o[3..].iter().map(|x| *x as usize).collect();
                let (off, cnt) = flat_offset(env.m, src.ty, &idxs, 0).ok_or(())?;
                let mut result_ty = src.ty;
                for &ix in &idxs {
                    result_ty = extract_type(env.m, result_ty, ix).ok_or(())?;
                }
                let vals: Vec<Scalar> = src.v.iter().skip(off).take(cnt).copied().collect();
                let d = getd!(o[2]);
                put!(
                    o[1],
                    Val {
                        ty: result_ty,
                        v: vals.into(),
                        ptr: None
                    }
                );
                if let Some((dx, dy)) = d {
                    let sl = |xs: &[f32]| -> Vec<f32> {
                        xs.iter().skip(off).take(cnt).copied().collect()
                    };
                    putd!(o[1], (sl(&dx), sl(&dy)));
                }
            }
            82 => {
                // OpCompositeInsert type id object composite literals...
                let obj = get!(o[2])?;
                let mut dst = get!(o[3])?;
                let idxs: Vec<usize> = o[4..].iter().map(|x| *x as usize).collect();
                let (off, cnt) =
                    flat_offset(env.m, dst.ty, &idxs, idxs.first().copied().unwrap_or(0))
                        .ok_or(())?;
                for (k, s) in obj.v.iter().take(cnt).enumerate() {
                    if off + k < dst.v.len() {
                        dst.v[off + k] = *s;
                    }
                }
                let dd = getd!(o[3]);
                let od = getd!(o[2]);
                let nd_len = dst.v.len();
                put!(o[1], dst);
                if dd.is_some() || od.is_some() {
                    let mut ndx = dd
                        .as_ref()
                        .map_or_else(|| alloc::vec![0.0f32; nd_len], |d| d.0.clone());
                    let mut ndy = dd
                        .as_ref()
                        .map_or_else(|| alloc::vec![0.0f32; nd_len], |d| d.1.clone());
                    if let Some((ox, oy)) = od {
                        for (k, xv) in ox.iter().take(cnt).enumerate() {
                            if off + k < ndx.len() {
                                ndx[off + k] = *xv;
                            }
                        }
                        for (k, yv) in oy.iter().take(cnt).enumerate() {
                            if off + k < ndy.len() {
                                ndy[off + k] = *yv;
                            }
                        }
                    }
                    putd!(o[1], (ndx, ndy));
                }
            }
            79 => {
                // OpVectorShuffle type id result v1 v2 literals...
                let a = get!(o[2])?;
                let b = get!(o[3])?;
                let mut v = Vec::new();
                for &lit in &o[4..] {
                    let src = if (lit as usize) < a.v.len() {
                        a.v[lit as usize]
                    } else {
                        b.v.get(lit as usize - a.v.len())
                            .copied()
                            .unwrap_or(Scalar::U(0))
                    };
                    v.push(src);
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None
                    }
                );
                {
                    let da = getd!(o[2]);
                    let db = getd!(o[3]);
                    if da.is_some() || db.is_some() {
                        let alen = a.v.len();
                        let mut ndx = Vec::new();
                        let mut ndy = Vec::new();
                        for &lit in &o[4..] {
                            let li = lit as usize;
                            if li < alen {
                                ndx.push(
                                    da.as_ref()
                                        .and_then(|d| d.0.get(li).copied())
                                        .unwrap_or(0.0),
                                );
                                ndy.push(
                                    da.as_ref()
                                        .and_then(|d| d.1.get(li).copied())
                                        .unwrap_or(0.0),
                                );
                            } else {
                                ndx.push(
                                    db.as_ref()
                                        .and_then(|d| d.0.get(li - alen).copied())
                                        .unwrap_or(0.0),
                                );
                                ndy.push(
                                    db.as_ref()
                                        .and_then(|d| d.1.get(li - alen).copied())
                                        .unwrap_or(0.0),
                                );
                            }
                        }
                        putd!(o[1], (ndx, ndy));
                    }
                }
            }
            77 => {
                let src = get!(o[2])?;
                let ix = get!(o[3])?.v.first().map_or(0, |s| s.u() as usize);
                let elem_ty = match env.m.types.get(&o[0]) {
                    Some(t) => type_id_of(env.m, t),
                    None => o[0],
                };
                let _ = elem_ty;
                let v = alloc::vec![src.v.get(ix).copied().unwrap_or(Scalar::U(0))];
                let d = getd!(o[2]);
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None
                    }
                );
                if let Some((dx, dy)) = d {
                    putd!(
                        o[1],
                        (
                            alloc::vec![dx.get(ix).copied().unwrap_or(0.0)],
                            alloc::vec![dy.get(ix).copied().unwrap_or(0.0)]
                        )
                    );
                }
            }
            78 => {
                let mut dst = get!(o[2])?;
                let obj = get!(o[3])?;
                let ix = get!(o[4])?.v.first().map_or(0, |s| s.u() as usize);
                if ix < dst.v.len() {
                    dst.v[ix] = obj.v.first().copied().unwrap_or(Scalar::U(0));
                }
                let dd = getd!(o[2]);
                let od = getd!(o[3]);
                let nd_len = dst.v.len();
                put!(o[1], dst);
                if dd.is_some() || od.is_some() {
                    let mut ndx = dd
                        .as_ref()
                        .map_or_else(|| alloc::vec![0.0f32; nd_len], |d| d.0.clone());
                    let mut ndy = dd
                        .as_ref()
                        .map_or_else(|| alloc::vec![0.0f32; nd_len], |d| d.1.clone());
                    if let Some((ox, oy)) = od {
                        if ix < ndx.len() {
                            ndx[ix] = ox.first().copied().unwrap_or(0.0);
                        }
                        if ix < ndy.len() {
                            ndy[ix] = oy.first().copied().unwrap_or(0.0);
                        }
                    }
                    putd!(o[1], (ndx, ndy));
                }
            }
            84 => {
                // OpTranspose matrix (column<->row)
                let src = get!(o[2])?;
                let (cols, rows) = match env.m.types.get(&src.ty) {
                    Some(Type::Matrix { col, count }) => {
                        (*count as usize, env.m.scalar_count(*col))
                    }
                    _ => return Err(()),
                };
                let mut v = alloc::vec![Scalar::U(0); cols * rows];
                for c in 0..cols {
                    for r in 0..rows {
                        v[r * cols + c] = src.v.get(c * rows + r).copied().unwrap_or(Scalar::U(0));
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None
                    }
                );
            }
            169 => {
                // OpSelect type id cond t f - scalar/vector condition per component or scalar bool.
                let cond = get!(o[2])?;
                let a = get!(o[3])?;
                let b = get!(o[4])?;
                let da = getd!(o[3]);
                let db = getd!(o[4]);
                let mut v = Vec::new();
                for i in 0..a.v.len().max(b.v.len()) {
                    let c = if cond.v.len() == 1 {
                        cond.v[0].truthy()
                    } else {
                        cond.v.get(i).map_or(false, |s| s.truthy())
                    };
                    v.push(if c {
                        a.v.get(i).copied().unwrap_or(Scalar::U(0))
                    } else {
                        b.v.get(i).copied().unwrap_or(Scalar::U(0))
                    });
                }
                let n = v.len();
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: v.into(),
                        ptr: None
                    }
                );
                if da.is_some() || db.is_some() {
                    let mut ndx = alloc::vec![0.0f32; n];
                    let mut ndy = alloc::vec![0.0f32; n];
                    for i in 0..n {
                        let c = if cond.v.len() == 1 {
                            cond.v[0].truthy()
                        } else {
                            cond.v.get(i).map_or(false, |s| s.truthy())
                        };
                        let (sx, sy) = if c { (&da, &da) } else { (&db, &db) };
                        let _ = sy;
                        ndx[i] = (if c { &da } else { &db })
                            .as_ref()
                            .and_then(|d| d.0.get(i).copied())
                            .unwrap_or(0.0);
                        ndy[i] = (if c { &da } else { &db })
                            .as_ref()
                            .and_then(|d| d.1.get(i).copied())
                            .unwrap_or(0.0);
                        let _ = sx;
                    }
                    putd!(o[1], (ndx, ndy));
                }
            }
            207..=214 => {
                // OpDPdx / OpDPdy / OpFwidth (+ Fine/Coarse): derivatives of the operand.
                let src = get!(o[2])?;
                let n = env.m.scalar_count(o[0]).max(1);
                let (dx, dy) = getd!(o[2]).unwrap_or_else(|| {
                    (
                        alloc::vec![0.0f32; src.v.len()],
                        alloc::vec![0.0f32; src.v.len()],
                    )
                });
                let mut out: Vec<Scalar> = Vec::with_capacity(n);
                for i in 0..n {
                    let (vx, vy) = (
                        dx.get(i).copied().unwrap_or(0.0),
                        dy.get(i).copied().unwrap_or(0.0),
                    );
                    let val = match opcode {
                        207 | 210 | 213 => vx,
                        208 | 211 | 214 => vy,
                        _ => vx.abs() + vy.abs(),
                    };
                    out.push(Scalar::F(val));
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: out.into(),
                        ptr: None
                    }
                );
            }
            5294 => {
                // OpEmitMeshTasksEXT groupCountX groupCountY groupCountZ [payload]
                let gx = get!(o[0])?.v.first().map_or(0, |s| s.u() as u32);
                let gy = get!(o[1])?.v.first().map_or(0, |s| s.u() as u32);
                let gz = get!(o[2])?.v.first().map_or(0, |s| s.u() as u32);
                env.mesh_launch = Some([gx, gy, gz]);
                if o.len() > 3 {
                    if let Ok(pv) = get!(o[3]) {
                        if let Some(ptr) = pv.ptr {
                            if let Some((mem, off)) = ptr_mem_off(env, acts, &ptr) {
                                let sz = env.m.size_of(ptr.elem).max(4);
                                let b = mem.borrow();
                                env.mesh_payload = Some(if off + sz <= b.len() {
                                    b[off..off + sz].to_vec()
                                } else {
                                    alloc::vec![0u8; sz]
                                });
                            }
                        }
                    }
                }
            }
            5295 => {
                // OpSetMeshOutputsEXT vertexCount primitiveCount
                let vc = get!(o[0])?.v.first().map_or(0, |s| s.u() as u32);
                let pc = get!(o[1])?.v.first().map_or(0, |s| s.u() as u32);
                env.mesh_outputs = Some((vc, pc));
            }
            218 => {
                // OpEmitVertex: snapshot every output variable as one emitted vertex.
                // Array outputs snapshot only the element last stored to (the emitted slot).
                let mut snap: Vec<(u32, u32, Vec<u8>)> = Vec::new();
                for (&var, info) in env.m.vars() {
                    if info.storage == 3 {
                        if let Some(Some(mem)) = env.globals.get(var as usize) {
                            let bytes = mem.borrow().clone();
                            if env.m.array_elem(info.pointee).is_some() {
                                let idx = env.last_arr_idx.get(&var).copied().unwrap_or(0);
                                let stride = env.m.array_stride_of(info.pointee).max(1);
                                let lo = (idx * stride).min(bytes.len());
                                let hi = ((idx + 1) * stride).min(bytes.len());
                                snap.push((var, idx as u32, bytes[lo..hi].to_vec()));
                            } else {
                                snap.push((var, 0, bytes));
                            }
                        }
                    }
                }
                env.cur_emit.push(snap);
            }
            219 => {
                // OpEndPrimitive
                if !env.cur_emit.is_empty() {
                    env.emitted.push(core::mem::take(&mut env.cur_emit));
                }
            }
            99 | 60 | 86 | 87 | 88 | 89 | 90 | 91 | 92 | 93 | 94 | 95 | 96 | 97 | 98 | 100
            | 101 | 102 | 103 | 104 | 105 | 106 | 107 | 305 | 306 | 307 | 308 | 309 | 310 | 311
            | 312 => match img_op(env, acts, opcode, o)? {
                Some(v) => {
                    put!(o[1], v);
                }
                None => {}
            },
            12 => {
                // OpExtInst: GLSL.std.450 subset.
                let v = ext_inst(env, acts, o)?;
                put!(o[1], v);
            }
            117 => {
                // OpConvertPtrToU
                let p = get!(o[2])?.ptr.ok_or(())?;
                let addr = if p.frame == PHYS_FRAME {
                    p.off as u64
                } else {
                    0
                };
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U(addr)]),
                        ptr: None
                    }
                );
            }
            120 => {
                // OpConvertUToPtr
                let a = get!(o[2])?.v.first().map_or(0, |s| s.u());
                let elem = env.m.pointee(o[0]).unwrap_or(o[0]);
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::new(),
                        ptr: Some(Ptr {
                            var: 0,
                            frame: PHYS_FRAME,
                            off: a as usize,
                            elem,
                        })
                    }
                );
            }
            121 | 122 | 123 => {
                // OpPtrCastToGeneric / OpGenericCastToPtr(+Explicit): preserve the pointer.
                let pv = get!(o[2])?;
                let elem = env.m.pointee(o[0]).unwrap_or(o[0]);
                let ptr = match pv.ptr {
                    Some(p) => p,
                    None => Ptr {
                        var: 0,
                        frame: PHYS_FRAME,
                        off: pv.v.first().map_or(0, |s| s.u()) as usize,
                        elem,
                    },
                };
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::new(),
                        ptr: Some(ptr)
                    }
                );
            }
            4473 => {
                // OpRayQueryInitializeKHR rq accel flags cull origin tmin dir tmax
                let rp = get!(o[0])?.ptr.ok_or(())?;
                let accel_val = get!(o[1])?;
                let flags = get!(o[2])?.v.first().map_or(0, |s| s.u() as u32);
                let cull = get!(o[3])?.v.first().map_or(0, |s| s.u() as u32);
                let origin_v = val_f(&get!(o[4])?);
                let tmin = get!(o[5])?.v.first().map_or(0.0, |s| s.f());
                let dir_v = val_f(&get!(o[6])?);
                let tmax = get!(o[7])?.v.first().map_or(0.0, |s| s.f());
                let origin = [origin_v[0], origin_v[1], origin_v[2]];
                let dir = [dir_v[0], dir_v[1], dir_v[2]];
                let accel = env.accels.get(&img_var_of(&accel_val)).cloned().ok_or(())?;
                let candidates = trace_hits(&accel, origin, dir, tmin, tmax, flags, cull);
                env.rayqueries.insert(
                    (rp.frame, rp.var),
                    RqState {
                        candidates,
                        idx: 0,
                        candidate: None,
                        committed: None,
                        flags,
                        origin,
                        dir,
                        tmin,
                        tmax,
                    },
                );
            }
            4477 => {
                // OpRayQueryProceedKHR type id rq
                let rp = get!(o[2])?.ptr.ok_or(())?;
                let key = (rp.frame, rp.var);
                let mut result = Scalar::U(0);
                if let Some(st) = env.rayqueries.get_mut(&key) {
                    loop {
                        if st.idx >= st.candidates.len() {
                            st.candidate = None;
                            break;
                        }
                        let cand = st.candidates[st.idx].clone();
                        st.idx += 1;
                        if !cand.aabb && cand.opaque {
                            rq_commit(st, cand);
                            continue;
                        }
                        st.candidate = Some(cand);
                        result = Scalar::U(1);
                        break;
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[result]),
                        ptr: None
                    }
                );
            }
            4476 => {
                // OpRayQueryConfirmIntersectionKHR rq
                let rp = get!(o[0])?.ptr.ok_or(())?;
                if let Some(st) = env.rayqueries.get_mut(&(rp.frame, rp.var)) {
                    if let Some(c) = st.candidate.clone() {
                        rq_commit(st, c);
                    }
                }
            }
            4475 => {
                // OpRayQueryGenerateIntersectionKHR rq t
                let rp = get!(o[0])?.ptr.ok_or(())?;
                let t = get!(o[1])?.v.first().map_or(0.0, |s| s.f());
                if let Some(st) = env.rayqueries.get_mut(&(rp.frame, rp.var)) {
                    if let Some(mut c) = st.candidate.clone() {
                        c.t = t;
                        c.generated = true;
                        rq_commit(st, c);
                    }
                }
            }
            4474 => {
                // OpRayQueryTerminateKHR rq
                let rp = get!(o[0])?.ptr.ok_or(())?;
                if let Some(st) = env.rayqueries.get_mut(&(rp.frame, rp.var)) {
                    st.idx = st.candidates.len();
                    st.candidate = None;
                }
            }
            4479 => {
                // OpRayQueryGetIntersectionTypeKHR type id rq intersection
                let rp = get!(o[2])?.ptr.ok_or(())?;
                let sel = get!(o[3])?.v.first().map_or(1, |s| s.u());
                let v = match env.rayqueries.get(&(rp.frame, rp.var)) {
                    Some(st) => {
                        if sel == 0 {
                            match &st.candidate {
                                Some(c) if c.aabb => 1,
                                Some(_) => 0,
                                None => 0,
                            }
                        } else {
                            match &st.committed {
                                None => 0,
                                Some(c) if c.generated => 2,
                                Some(_) => 1,
                            }
                        }
                    }
                    None => 0,
                };
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U(v)]),
                        ptr: None
                    }
                );
            }
            6016..=6032 => {
                // OpRayQueryGet*KHR getters: type id rq intersection
                let rp = get!(o[2])?.ptr.ok_or(())?;
                let sel = get!(o[3])?.v.first().map_or(1, |s| s.u());
                let st_opt = env.rayqueries.get(&(rp.frame, rp.var)).cloned();
                let hit: Option<RqHit> = st_opt.as_ref().and_then(|st| {
                    if sel == 0 {
                        st.candidate.clone()
                    } else {
                        st.committed.clone()
                    }
                });
                let kind = elem_kind(env.m, o[0]);
                let n = env.m.scalar_count(o[0]).max(1);
                let mut vals: Vec<Scalar> = Vec::new();
                let push_f =
                    |vals: &mut Vec<Scalar>, x: f32| vals.push(convert_scalar(Scalar::F(x), kind));
                match opcode {
                    6016 => push_f(&mut vals, st_opt.as_ref().map_or(0.0, |s| s.tmin)),
                    6017 => vals.push(Scalar::U(u64::from(st_opt.as_ref().map_or(0, |s| s.flags)))),
                    6018 => push_f(&mut vals, hit.as_ref().map_or(0.0, |h| h.t)),
                    6019 => vals.push(Scalar::I(i64::from(
                        hit.as_ref().map_or(0, |h| h.custom as i32),
                    ))),
                    6020 => vals.push(Scalar::I(i64::from(
                        hit.as_ref().map_or(0, |h| h.inst_id as i32),
                    ))),
                    6021 => {
                        // BuiltInCullMask shares this number in other contexts; here it is
                        // OpRayQueryGetIntersectionInstanceShaderBindingTableRecordOffsetKHR.
                        vals.push(Scalar::U(u64::from(hit.as_ref().map_or(0, |h| h.sbt))))
                    }
                    6022 => vals.push(Scalar::U(u64::from(hit.as_ref().map_or(0, |h| h.geom)))),
                    6023 => vals.push(Scalar::I(i64::from(
                        hit.as_ref().map_or(0, |h| h.prim as i32),
                    ))),
                    6024 => {
                        push_f(&mut vals, hit.as_ref().map_or(0.0, |h| h.bary[0]));
                        push_f(&mut vals, hit.as_ref().map_or(0.0, |h| h.bary[1]));
                    }
                    6025 => vals.push(Scalar::U(if hit.as_ref().map_or(false, |h| h.front) {
                        1
                    } else {
                        0
                    })),
                    6026 => vals.push(Scalar::U(if hit.as_ref().map_or(false, |h| h.opaque) {
                        1
                    } else {
                        0
                    })),
                    6027 => {
                        let d = hit.as_ref().map_or([0.0, 1.0, 0.0], |h| h.obj_dir);
                        for x in d {
                            push_f(&mut vals, x);
                        }
                    }
                    6028 => {
                        let d = hit.as_ref().map_or([0.0; 3], |h| h.obj_origin);
                        for x in d {
                            push_f(&mut vals, x);
                        }
                    }
                    6029 => {
                        let d = st_opt.as_ref().map_or([0.0, 1.0, 0.0], |s| s.dir);
                        for x in d {
                            push_f(&mut vals, x);
                        }
                    }
                    6030 => {
                        let d = st_opt.as_ref().map_or([0.0; 3], |s| s.origin);
                        for x in d {
                            push_f(&mut vals, x);
                        }
                    }
                    6031 => {
                        let m = hit.as_ref().map_or(
                            [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                            |h| h.o2w,
                        );
                        for x in mat_cols(&m) {
                            vals.push(x);
                        }
                    }
                    6032 => {
                        let m = hit.as_ref().map_or(
                            [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                            |h| h.w2o,
                        );
                        for x in mat_cols(&m) {
                            vals.push(x);
                        }
                    }
                    _ => {}
                }
                vals.resize(n, Scalar::U(0));
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: vals.into(),
                        ptr: None
                    }
                );
            }
            4445 => {
                // OpTraceRayKHR accel flags cull sbtOffset sbtStride missIndex origin tmin dir tmax payload
                let accel_val = get!(o[0])?;
                let flags = get!(o[1])?.v.first().map_or(0, |s| s.u() as u32);
                let cull = get!(o[2])?.v.first().map_or(0, |s| s.u() as u32);
                let miss_idx = get!(o[5])?.v.first().map_or(0, |s| s.u() as u32);
                let origin_v = val_f(&get!(o[6])?);
                let tmin = get!(o[7])?.v.first().map_or(0.0, |s| s.f());
                let dir_v = val_f(&get!(o[8])?);
                let tmax = get!(o[9])?.v.first().map_or(0.0, |s| s.f());
                let payload_ptr = get!(o[10])?.ptr.ok_or(())?;
                let payload_ptr = payload_ptr.clone();
                trace_ray_exec(
                    env,
                    acts,
                    &accel_val,
                    flags,
                    cull,
                    miss_idx,
                    [origin_v[0], origin_v[1], origin_v[2]],
                    [dir_v[0], dir_v[1], dir_v[2]],
                    tmin,
                    tmax,
                    &payload_ptr,
                )?;
            }
            4446 => {
                // OpExecuteCallableKHR sbtIndex payload
                let idx = get!(o[0])?.v.first().map_or(0, |s| s.u() as u32);
                let payload_ptr = get!(o[1])?.ptr.ok_or(())?.clone();
                let rt = env.rt.clone().ok_or(())?;
                let Some(&(_kind, midx)) = rt.callable_sbt.get(idx as usize) else {
                    return Err(());
                };
                let module = rt.callable.get(midx as usize).cloned().ok_or(())?;
                let (pmem, poff) = ptr_mem_off(env, acts, &payload_ptr).ok_or(())?;
                let psz = env.m.size_of(payload_ptr.elem).max(4);
                let mut payload = {
                    let b = pmem.borrow();
                    if poff + psz <= b.len() {
                        b[poff..poff + psz].to_vec()
                    } else {
                        alloc::vec![0u8; psz]
                    }
                };
                let origin = env.template.ray_origin;
                let dir = env.template.ray_dir;
                let _ = run_rt_stage(
                    env,
                    &module,
                    5318,
                    None,
                    origin,
                    dir,
                    env.template.ray_tmin,
                    env.template.ray_tmax,
                    env.template.incoming_flags,
                    &mut payload,
                )?;
                let mut b = pmem.borrow_mut();
                if b.len() < poff + psz {
                    b.resize(poff + psz, 0);
                }
                let n = payload.len().min(psz);
                b[poff..poff + n].copy_from_slice(&payload[..n]);
            }
            4448 | 5335 => {
                // OpIgnoreIntersectionKHR/NV: drop this candidate (any-hit) by discarding.
                env.discarded = true;
                return Ok(None);
            }
            4449 | 5336 => {
                // OpTerminateRayKHR/NV: equivalent to return for this invocation.
                return Ok(None);
            }
            5334 => {
                // OpReportIntersectionKHR hitT hitKind -> bool. Accepted when inside
                // [tmin, tmax] (tmax shrinks to each accepted report) and, for a
                // non-opaque box, not ignored by any-hit, which runs right here
                // with the snapshotted hit-attribute variable.
                let t = get!(o[2])?.v.first().map_or(0.0, |s| s.f());
                let kind = get!(o[3])?.v.first().map_or(0, |s| s.u() as u32);
                let tmax = env
                    .reports
                    .iter()
                    .fold(env.template.ray_tmax, |m, r| m.min(r.t));
                let mut accept = t >= env.template.ray_tmin && t <= tmax;
                if accept {
                    let attrs = payload_var(env.m, 5339).and_then(|hv| {
                        env.globals
                            .get(hv as usize)
                            .and_then(|g| g.as_ref())
                            .map(|mem| mem.borrow().clone())
                    });
                    if let Some(is) = env.template.isect.clone() {
                        if let (false, Some(amod)) = (is.hit.opaque, &is.anyhit) {
                            let cand = RqHit {
                                t,
                                kind,
                                attrs: attrs.clone(),
                                ..is.hit.clone()
                            };
                            let mut payload = is.payload.borrow().clone();
                            let tpl = &env.template;
                            let (ignored, _) = run_rt_stage(
                                env,
                                amod,
                                5315,
                                Some(&cand),
                                tpl.ray_origin,
                                tpl.ray_dir,
                                tpl.ray_tmin,
                                tmax,
                                tpl.incoming_flags,
                                &mut payload,
                            )?;
                            *is.payload.borrow_mut() = payload;
                            accept = !ignored;
                        }
                    }
                    if accept {
                        env.reports.push(RtReport { t, kind, attrs });
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U(accept as u64)]),
                        ptr: None
                    }
                );
            }
            5359 | 4457 => {
                // Cooperative matrix load (NV/KHR): result = load(ptr, stride, columnMajor)
                let (comp, rows, cols) = coop_dims(env.m, o[0]).ok_or(())?;
                let pv = get!(o[2])?;
                let ptr = pv.ptr.ok_or(())?;
                let (stride, col_major) = if opcode == 4457 {
                    // KHR: Pointer, MemoryLayout(const), [Stride]
                    let layout = get!(o[3])?.v.first().map_or(0, |s| s.u());
                    let st = if o.len() > 4 {
                        get!(o[4])?.v.first().map_or(0, |s| s.u() as usize)
                    } else if layout == 1 {
                        rows
                    } else {
                        cols
                    };
                    (st, layout == 1)
                } else {
                    (
                        get!(o[3])?.v.first().map_or(0, |s| s.u() as usize),
                        get!(o[4])?.v.first().map_or(false, |s| s.truthy()),
                    )
                };
                let (mem, base) = ptr_mem_off(env, acts, &ptr).ok_or(())?;
                let bytes = mem.borrow().clone();
                let csz = env.m.size_of(comp).max(1);
                let mut out: Vec<Scalar> = Vec::with_capacity(rows * cols);
                for r in 0..rows {
                    for c in 0..cols {
                        let ei = if col_major {
                            c * stride + r
                        } else {
                            r * stride + c
                        };
                        out.extend(env.m.read_at(comp, &bytes, base + ei * csz));
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: out.into(),
                        ptr: None
                    }
                );
            }
            5360 | 4458 => {
                // Cooperative matrix store: store(ptr, object, stride, columnMajor)
                let pv = get!(o[0])?;
                let ptr = pv.ptr.ok_or(())?;
                let obj = get!(o[1])?;
                let (comp, rows, cols) = coop_dims(env.m, obj.ty).ok_or(())?;
                let (stride, col_major) = if opcode == 4458 {
                    let layout = get!(o[2])?.v.first().map_or(0, |s| s.u());
                    let st = if o.len() > 3 {
                        get!(o[3])?.v.first().map_or(0, |s| s.u() as usize)
                    } else if layout == 1 {
                        rows
                    } else {
                        cols
                    };
                    (st, layout == 1)
                } else {
                    (
                        get!(o[2])?.v.first().map_or(0, |s| s.u() as usize),
                        get!(o[3])?.v.first().map_or(false, |s| s.truthy()),
                    )
                };
                let (mem, base) = ptr_mem_off(env, acts, &ptr).ok_or(())?;
                let csz = env.m.size_of(comp).max(1);
                let mut b = mem.borrow_mut();
                for r in 0..rows {
                    for c in 0..cols {
                        let ei = if col_major {
                            c * stride + r
                        } else {
                            r * stride + c
                        };
                        let off = base + ei * csz;
                        if b.len() < off + csz {
                            b.resize(off + csz, 0);
                        }
                        let v = obj.v.get(r * cols + c).copied().unwrap_or(Scalar::U(0));
                        env.m.write_at(comp, &mut b, off, &[v]);
                    }
                }
            }
            5361 | 4459 => {
                // Cooperative matrix multiply-add: C + A*B (row-major logical layout)
                let a = get!(o[2])?;
                let b = get!(o[3])?;
                let c = get!(o[4])?;
                let (_ac, arows, ak) = coop_dims(env.m, a.ty).ok_or(())?;
                let (_bc, _bk, bcols) = coop_dims(env.m, b.ty).ok_or(())?;
                let kind = elem_kind(env.m, o[0]);
                let mut out: Vec<Scalar> = Vec::with_capacity(arows * bcols);
                for r in 0..arows {
                    for col in 0..bcols {
                        let mut acc = c.v.get(r * bcols + col).map_or(0.0, |s| s.f());
                        for k in 0..ak {
                            acc += a.v.get(r * ak + k).map_or(0.0, |s| s.f())
                                * b.v.get(k * bcols + col).map_or(0.0, |s| s.f());
                        }
                        out.push(convert_scalar(Scalar::F(acc), kind));
                    }
                }
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: out.into(),
                        ptr: None
                    }
                );
            }
            5362 | 4460 => {
                // Cooperative matrix length of a type
                let (_comp, rows, cols) = coop_dims(env.m, o[2]).ok_or(())?;
                put!(
                    o[1],
                    Val {
                        ty: o[0],
                        v: SmallVals::from_slice(&[Scalar::U((rows * cols) as u64)]),
                        ptr: None
                    }
                );
            }
            109..=205 => {
                let v = arith(env, acts, opcode, o, ikind)?;
                let d = propagate_deriv(env.m, &env.regs, acts, opcode, o, &v);
                put!(o[1], v);
                if let Some(d) = d {
                    putd!(o[1], d);
                }
            }
            _ => {
                return Err(());
            }
        }
    }
    Ok(None)
}

// ---- textures ----

fn tex_bpp(fmt: u32) -> usize {
    match fmt {
        9 | 10 | 13 | 14 => 1,
        16 | 17 | 20 | 70 | 71 | 74 | 75 | 76 | 124 => 2,
        37 | 38 | 41 | 42 | 43 | 44 | 50 | 51 | 77 | 78 | 81 | 82 | 83 | 98 | 99 | 100 | 125
        | 126 | 129 => 4,
        91 | 92 | 95 | 96 | 97 | 101 | 102 | 103 | 110 | 111 | 112 => 8,
        104 | 105 | 106 => 12,
        107 | 108 | 109 => 16,
        _ => 4,
    }
}

fn srgb_decode(c: f32) -> f32 {
    let c = (c / 255.0).clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        crate::spirv::pow_f((c + 0.055) / 1.055, 2.4)
    }
}
fn srgb_encode(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * crate::spirv::pow_f(c, 1.0 / 2.4) - 0.055
    }
}
fn half_to_f32(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1f) as i32;
    let mant = f32::from(h & 0x3ff) / 1024.0;
    if exp == 31 {
        return sign * if mant > 0.0 { f32::NAN } else { f32::INFINITY };
    }
    if exp == 0 {
        return sign * mant * 6.1035e-5;
    }
    sign * (1.0 + mant) * exp_f((exp - 15) as f32 * core::f32::consts::LN_2)
}
fn f32_to_half(x: f32) -> u16 {
    if x != x {
        return 0x7e00;
    }
    let sign = if x.is_sign_negative() { 0x8000u32 } else { 0 };
    let a = x.abs();
    if a >= 65504.0 {
        return (sign | 0x7c00) as u16;
    }
    if a < 6.1035e-5 {
        return (sign | ((a / 6.1035e-5 * 1024.0 + 0.5) as u32 & 0x3ff)) as u16;
    }
    let bits = a.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    (sign | ((exp as u32) << 10) | ((bits & 0x7f_ffff) >> 13)) as u16
}

/// Decodes one texel (4 components, missing ones zero except alpha=1 for float formats).
fn texel_decode(data: &[u8], off: usize, fmt: u32) -> [Scalar; 4] {
    let u8at = |i: usize| -> u64 { u64::from(*data.get(off + i).unwrap_or(&0)) };
    let u16at = |i: usize| -> u64 {
        u64::from(*data.get(off + i * 2).unwrap_or(&0))
            | u64::from(*data.get(off + i * 2 + 1).unwrap_or(&0)) << 8
    };
    let u32at = |i: usize| -> u32 {
        let mut b = [0u8; 4];
        for k in 0..4 {
            b[k] = *data.get(off + i * 4 + k).unwrap_or(&0);
        }
        u32::from_le_bytes(b)
    };
    let f32at = |i: usize| f32::from_bits(u32at(i));
    let pad_f = |mut v: Vec<Scalar>| -> [Scalar; 4] {
        while v.len() < 4 {
            v.push(if v.len() == 3 {
                Scalar::F(1.0)
            } else {
                Scalar::F(0.0)
            });
        }
        [v[0], v[1], v[2], v[3]]
    };
    let pad_i = |mut v: Vec<Scalar>| -> [Scalar; 4] {
        while v.len() < 4 {
            v.push(if v.len() == 3 {
                Scalar::U(1)
            } else {
                Scalar::U(0)
            });
        }
        [v[0], v[1], v[2], v[3]]
    };
    let un8 = |i: usize| Scalar::F(u8at(i) as f32 / 255.0);
    let sn8 =
        |i: usize| Scalar::F((((u8at(i) as i64) << 56 >> 56) as f32 / 127.0).clamp(-1.0, 1.0));
    let un16 = |i: usize| Scalar::F(u16at(i) as f32 / 65535.0);
    let sn16 =
        |i: usize| Scalar::F((((u16at(i) as i64) << 48 >> 48) as f32 / 32767.0).clamp(-1.0, 1.0));
    let srgb8 = |i: usize| Scalar::F(srgb_decode(u8at(i) as f32));
    match fmt {
        9 => pad_f(alloc::vec![un8(0)]),
        10 => pad_f(alloc::vec![sn8(0)]),
        13 => pad_i(alloc::vec![Scalar::U(u8at(0))]),
        14 => pad_i(alloc::vec![Scalar::I((u8at(0) as i64) << 56 >> 56)]),
        16 => pad_f(alloc::vec![un8(0), un8(1)]),
        17 => pad_f(alloc::vec![sn8(0), sn8(1)]),
        20 => pad_i(alloc::vec![Scalar::U(u8at(0)), Scalar::U(u8at(1))]),
        37 | 51 => pad_f(alloc::vec![un8(0), un8(1), un8(2), un8(3)]),
        38 => pad_f(alloc::vec![sn8(0), sn8(1), sn8(2), sn8(3)]),
        41 => pad_i((0..4).map(|i| Scalar::U(u8at(i))).collect()),
        42 => pad_i(
            (0..4)
                .map(|i| Scalar::I((u8at(i) as i64) << 56 >> 56))
                .collect(),
        ),
        43 => pad_f(alloc::vec![srgb8(0), srgb8(1), srgb8(2), un8(3)]),
        44 => pad_f(alloc::vec![un8(2), un8(1), un8(0), un8(3)]),
        50 => pad_f(alloc::vec![srgb8(2), srgb8(1), srgb8(0), un8(3)]),
        70 => pad_f(alloc::vec![un16(0)]),
        71 => pad_f(alloc::vec![sn16(0)]),
        74 => pad_i(alloc::vec![Scalar::U(u16at(0))]),
        75 => pad_i(alloc::vec![Scalar::I((u16at(0) as i64) << 48 >> 48)]),
        76 => pad_f(alloc::vec![Scalar::F(half_to_f32(u16at(0) as u16))]),
        77 => pad_f(alloc::vec![un16(0), un16(1)]),
        78 => pad_f(alloc::vec![sn16(0), sn16(1)]),
        81 => pad_i(alloc::vec![Scalar::U(u16at(0)), Scalar::U(u16at(1))]),
        82 => pad_i(alloc::vec![
            Scalar::I((u16at(0) as i64) << 48 >> 48),
            Scalar::I((u16at(1) as i64) << 48 >> 48)
        ]),
        83 => pad_f(alloc::vec![
            Scalar::F(half_to_f32(u16at(0) as u16)),
            Scalar::F(half_to_f32(u16at(1) as u16))
        ]),
        91 => pad_f((0..4).map(|i| un16(i)).collect()),
        92 => pad_f((0..4).map(|i| sn16(i)).collect()),
        95 => pad_i((0..4).map(|i| Scalar::U(u16at(i))).collect()),
        96 => pad_i(
            (0..4)
                .map(|i| Scalar::I((u16at(i) as i64) << 48 >> 48))
                .collect(),
        ),
        97 => pad_f(
            (0..4)
                .map(|i| Scalar::F(half_to_f32(u16at(i) as u16)))
                .collect(),
        ),
        98 => pad_i(alloc::vec![Scalar::U(u64::from(u32at(0)))]),
        99 => pad_i(alloc::vec![Scalar::I(i64::from(u32at(0) as i32))]),
        100 | 126 | 129 => pad_f(alloc::vec![Scalar::F(f32at(0))]),
        101 => pad_i(alloc::vec![
            Scalar::U(u64::from(u32at(0))),
            Scalar::U(u64::from(u32at(1)))
        ]),
        102 => pad_i(alloc::vec![
            Scalar::I(i64::from(u32at(0) as i32)),
            Scalar::I(i64::from(u32at(1) as i32))
        ]),
        103 => pad_f(alloc::vec![Scalar::F(f32at(0)), Scalar::F(f32at(1))]),
        104 => pad_i((0..3).map(|i| Scalar::U(u64::from(u32at(i)))).collect()),
        105 => pad_i(
            (0..3)
                .map(|i| Scalar::I(i64::from(u32at(i) as i32)))
                .collect(),
        ),
        106 => pad_f((0..3).map(|i| Scalar::F(f32at(i))).collect()),
        107 => pad_i((0..4).map(|i| Scalar::U(u64::from(u32at(i)))).collect()),
        108 => pad_i(
            (0..4)
                .map(|i| Scalar::I(i64::from(u32at(i) as i32)))
                .collect(),
        ),
        109 => pad_f((0..4).map(|i| Scalar::F(f32at(i))).collect()),
        110 => {
            let mut b = [0u8; 8];
            for k in 0..8 {
                b[k] = *data.get(off + k).unwrap_or(&0);
            }
            pad_i(alloc::vec![Scalar::U(u64::from_le_bytes(b))])
        }
        112 => {
            let mut b = [0u8; 8];
            for k in 0..8 {
                b[k] = *data.get(off + k).unwrap_or(&0);
            }
            pad_f(alloc::vec![Scalar::D(f64::from_bits(u64::from_le_bytes(
                b
            )))])
        }
        124 => pad_f(alloc::vec![Scalar::F(u16at(0) as f32 / 65535.0)]),
        _ => pad_f(alloc::vec![un8(0), un8(1), un8(2), un8(3)]),
    }
}

fn texel_encode(fmt: u32, vals: &[Scalar], data: &mut Vec<u8>, off: usize) {
    let put = |data: &mut Vec<u8>, o: usize, bytes: &[u8]| {
        if data.len() < o + bytes.len() {
            data.resize(o + bytes.len(), 0);
        }
        data[o..o + bytes.len()].copy_from_slice(bytes);
    };
    let g = |i: usize| vals.get(i).map_or(0.0f32, |s| s.f());
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    match fmt {
        9 => put(data, off, &[q(g(0))]),
        10 | 38 => put(
            data,
            off,
            &[(g(0).clamp(-1.0, 1.0) * 127.0 + 0.5) as i8 as u8],
        ),
        37 | 51 => put(data, off, &[q(g(0)), q(g(1)), q(g(2)), q(g(3))]),
        43 => put(
            data,
            off,
            &[
                q(srgb_encode(g(0))),
                q(srgb_encode(g(1))),
                q(srgb_encode(g(2))),
                q(g(3)),
            ],
        ),
        44 => put(data, off, &[q(g(2)), q(g(1)), q(g(0)), q(g(3))]),
        50 => put(
            data,
            off,
            &[
                q(srgb_encode(g(2))),
                q(srgb_encode(g(1))),
                q(srgb_encode(g(0))),
                q(g(3)),
            ],
        ),
        83 => put(
            data,
            off,
            &[
                f32_to_half(g(0)).to_le_bytes(),
                f32_to_half(g(1)).to_le_bytes(),
            ]
            .concat(),
        ),
        97 => {
            let mut b = Vec::new();
            for v in vals.iter().take(4) {
                b.extend_from_slice(&f32_to_half(v.f()).to_le_bytes());
            }
            put(data, off, &b);
        }
        100 | 126 | 129 => put(data, off, &g(0).to_le_bytes()),
        103 => put(
            data,
            off,
            &[g(0).to_le_bytes(), g(1).to_le_bytes()].concat(),
        ),
        106 => {
            let mut b = Vec::new();
            for v in vals.iter().take(3) {
                b.extend_from_slice(&v.f().to_le_bytes());
            }
            put(data, off, &b);
        }
        109 => {
            let mut b = Vec::new();
            for v in vals.iter().take(4) {
                b.extend_from_slice(&v.f().to_le_bytes());
            }
            put(data, off, &b);
        }
        98 => put(
            data,
            off,
            &(vals.first().map_or(0, |s| s.u()) as u32).to_le_bytes(),
        ),
        41 => put(
            data,
            off,
            &(0..4)
                .map(|i| vals.get(i).map_or(0, |s| s.u()) as u8)
                .collect::<Vec<_>>(),
        ),
        124 => put(
            data,
            off,
            &((g(0).clamp(0.0, 1.0) * 65535.0 + 0.5) as u16).to_le_bytes(),
        ),
        _ => put(data, off, &[q(g(0)), q(g(1)), q(g(2)), q(g(3))]),
    }
}

fn elem_kind(m: &Module, ty: u32) -> u8 {
    match m.type_info(ty) {
        Some(Type::Float { bits: 64 }) => 1,
        Some(Type::Float { .. }) => 0,
        Some(Type::Int { signed: true, .. }) => 3,
        Some(Type::Int { .. }) => 2,
        Some(Type::Vector { elem, .. }) => elem_kind(m, *elem),
        Some(Type::Matrix { col, .. }) => elem_kind(m, *col),
        _ => 0,
    }
}
fn convert_scalar(s: Scalar, kind: u8) -> Scalar {
    match kind {
        1 => Scalar::D(s.f() as f64),
        2 => Scalar::U(s.u()),
        3 => Scalar::I(s.i()),
        _ => Scalar::F(s.f()),
    }
}

fn wrap_tap(i: i64, size: i64, mode: u32) -> Option<i64> {
    if size <= 0 {
        return None;
    }
    match mode {
        0 => Some(i.rem_euclid(size)),
        1 => {
            let p = 2 * size;
            let m = i.rem_euclid(p);
            Some(if m >= size { p - 1 - m } else { m })
        }
        2 => Some(i.clamp(0, size - 1)),
        4 => {
            let m = i.rem_euclid(2 * size);
            Some(if m >= size { 2 * size - 1 - m } else { m })
        }
        _ => (0..size).contains(&i).then_some(i),
    }
}

fn texel_offset(
    tex: &Texture,
    level: usize,
    layer: u32,
    sample: u32,
    x: i64,
    y: i64,
    z: i64,
) -> usize {
    let lv = tex.levels[level.min(tex.levels.len() - 1)];
    let bpp = tex_bpp(tex.format);
    let (xx, yy, zz) = (x.max(0) as usize, y.max(0) as usize, z.max(0) as usize);
    let pix = if tex.dim == 2 {
        ((layer as usize) * (lv.h as usize) + yy) * (lv.w as usize) + xx
    } else if tex.dim == 0 || tex.dim == 5 {
        xx
    } else {
        (((layer as usize) * (lv.d.max(1) as usize) + zz) * (lv.h.max(1) as usize) + yy)
            * (lv.w as usize)
            + xx
    };
    lv.off as usize
        + (pix * (tex.samples as usize) + (sample as usize).min((tex.samples.max(1) - 1) as usize))
            * bpp
}

fn fetch_texel_float(
    _env: &Env,
    tex: &Texture,
    level: usize,
    layer: u32,
    x: i64,
    y: i64,
    z: i64,
) -> [f32; 4] {
    let lv = tex.levels[level.min(tex.levels.len() - 1)];
    if x < 0
        || y < 0
        || z < 0
        || x >= lv.w as i64
        || y >= lv.h.max(1) as i64
        || z >= lv.d.max(1) as i64
        || layer >= tex.layers.max(1)
    {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let off = texel_offset(tex, level, layer, 0, x, y, z);
    let vals = texel_decode(&tex.data.borrow(), off, tex.format);
    [vals[0].f(), vals[1].f(), vals[2].f(), vals[3].f()]
}

fn sample_level(
    env: &Env,
    tex: &Texture,
    samp: &SamplerParams,
    level: usize,
    layer: u32,
    u: f32,
    v: f32,
    w3: f32,
    linear: bool,
) -> [f32; 4] {
    let _ = env;
    let lv = tex.levels[level.min(tex.levels.len() - 1)];
    let (tw, th) = (lv.w.max(1) as i64, lv.h.max(1) as i64);
    let (gx, gy) = if samp.unnormalized {
        (u, v)
    } else {
        (u * tw as f32 - 0.5, v * th as f32 - 0.5)
    };
    let zz = if tex.dim == 2 { 0 } else { w3.max(0.0) as i64 };
    let tap = |i: i64, j: i64| -> Option<[f32; 4]> {
        let wi = wrap_tap(i, tw, samp.addr[0])?;
        let wj = wrap_tap(j, th, samp.addr[1])?;
        Some(fetch_texel_float(env, tex, level, layer, wi, wj, zz))
    };
    if !linear {
        let i = floor_f(gx + 0.5) as i64;
        let j = floor_f(gy + 0.5) as i64;
        tap(i, j).unwrap_or(samp.border)
    } else {
        let i0 = floor_f(gx) as i64;
        let j0 = floor_f(gy) as i64;
        let (fx, fy) = (gx - i0 as f32, gy - j0 as f32);
        let c00 = tap(i0, j0).unwrap_or(samp.border);
        let c10 = tap(i0 + 1, j0).unwrap_or(samp.border);
        let c01 = tap(i0, j0 + 1).unwrap_or(samp.border);
        let c11 = tap(i0 + 1, j0 + 1).unwrap_or(samp.border);
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            out[k] = (c00[k] * (1.0 - fx) + c10[k] * fx) * (1.0 - fy)
                + (c01[k] * (1.0 - fx) + c11[k] * fx) * fy;
        }
        out
    }
}

fn sample_texture(
    env: &Env,
    tex: &Texture,
    samp: &SamplerParams,
    coord: [f32; 4],
    lod: f32,
    bias: f32,
) -> [f32; 4] {
    let mut lod = lod + bias + samp.lod_bias;
    if samp.max_lod > 0.0 {
        lod = lod.clamp(samp.min_lod, samp.max_lod);
    } else {
        lod = lod.max(samp.min_lod);
    }
    let max_level = (tex.levels.len().saturating_sub(1)) as f32;
    let (mut u, mut v, mut w3, mut layer) = (coord[0], coord[1], coord[2], 0u32);
    if tex.dim == 3 {
        // cube: select face and 2D coordinate from the direction
        let (x, y, z) = (coord[0], coord[1], coord[2]);
        let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
        let (face, fu, fv) = if ax >= ay && ax >= az {
            if x >= 0.0 {
                (0u32, -z / ax, -y / ax)
            } else {
                (1, z / ax, -y / ax)
            }
        } else if ay >= az {
            if y >= 0.0 {
                (2, x / ay, z / ay)
            } else {
                (3, x / ay, -z / ay)
            }
        } else if z >= 0.0 {
            (4, x / az, y / az)
        } else {
            (5, -x / az, y / az)
        };
        u = fu * 0.5 + 0.5;
        v = fv * 0.5 + 0.5;
        layer = face;
        w3 = 0.0;
    } else if tex.dim == 1 && tex.layers > 1 {
        layer = floor_f(coord[2]).max(0.0) as u32;
        w3 = 0.0;
    } else if tex.dim == 0 {
        layer = floor_f(coord[1]).max(0.0) as u32;
        v = 0.0;
    }
    let level_float = lod.clamp(0.0, max_level);
    if lod <= 0.0 {
        return sample_level(
            env,
            tex,
            samp,
            tex.base_level as usize,
            layer,
            u,
            v,
            w3,
            samp.mag == 1,
        );
    }
    let (lo, hi) = (floor_f(level_float) as usize, ceil_f(level_float) as usize);
    let frac = level_float - lo as f32;
    let spat_linear = matches!(samp.min, 1 | 3 | 5);
    let c_lo = sample_level(
        env,
        tex,
        samp,
        tex.base_level as usize + lo,
        layer,
        u,
        v,
        w3,
        spat_linear,
    );
    if frac <= 0.0 || samp.mip_mode == 0 {
        return c_lo;
    }
    let c_hi = sample_level(
        env,
        tex,
        samp,
        tex.base_level as usize + hi.min(tex.levels.len().saturating_sub(1)),
        layer,
        u,
        v,
        w3,
        spat_linear,
    );
    let mut out = [0.0f32; 4];
    for k in 0..4 {
        out[k] = c_lo[k] * (1.0 - frac) + c_hi[k] * frac;
    }
    out
}

struct ImgOperands {
    lod: Option<f32>,
    bias: f32,
    sample: u32,
}

fn parse_img_operands(env: &Env, acts: &[Activation], ops: &[u32], start: usize) -> ImgOperands {
    let mut out = ImgOperands {
        lod: None,
        bias: 0.0,
        sample: 0,
    };
    if start >= ops.len() {
        return out;
    }
    let getv = |id: u32| -> Option<Scalar> {
        env.regs
            .get(id as usize)
            .and_then(|o| o.as_ref())
            .cloned()
            .or_else(|| env.m.consts.get(&id).cloned())
            .and_then(|v| v.v.into_iter().next())
    };
    let mask = ops[start];
    // Validate the mask against the remaining operand count before trusting it.
    let mut need = 0usize;
    if mask & 0x1 != 0 {
        need += 1;
    }
    if mask & 0x2 != 0 {
        need += 1;
    }
    if mask & 0x4 != 0 {
        need += 2;
    }
    if mask & 0x8 != 0 {
        need += 1;
    }
    if mask & 0x10 != 0 {
        need += 1;
    }
    if mask & 0x20 != 0 {
        need += 1;
    }
    if mask & 0x100 != 0 {
        need += 1;
    }
    if mask & 0x200 != 0 {
        need += 1;
    }
    if mask & !0x337u32 != 0 || ops.len() - start - 1 != need {
        return out;
    }
    let mut i = start + 1;
    let mut take = |i: &mut usize| -> Option<Scalar> {
        let id = *ops.get(*i)?;
        *i += 1;
        getv(id)
    };
    if mask & 0x1 != 0 {
        out.bias = take(&mut i).map_or(0.0, |s| s.f());
    }
    if mask & 0x2 != 0 {
        out.lod = take(&mut i).map(|s| s.f());
    }
    if mask & 0x4 != 0 {
        let _ = take(&mut i);
        let _ = take(&mut i);
    }
    if mask & 0x8 != 0 {
        let _ = take(&mut i);
    }
    if mask & 0x10 != 0 {
        let _ = take(&mut i);
    }
    if mask & 0x20 != 0 {
        let _ = take(&mut i);
    }
    if mask & 0x100 != 0 {
        out.sample = take(&mut i).map_or(0, |s| s.u() as u32);
    }
    let _ = take;
    out
}

fn img_var_of(v: &Val) -> u32 {
    v.v.first().map_or(0, |s| s.u() as u32)
}
fn val_f(v: &Val) -> [f32; 4] {
    let g = |i: usize| v.v.get(i).map_or(if i == 3 { 1.0 } else { 0.0 }, |s| s.f());
    [g(0), g(1), g(2), g(3)]
}
fn val_i(v: &Val) -> [i64; 4] {
    let g = |i: usize| v.v.get(i).map_or(0, |s| s.i());
    [g(0), g(1), g(2), g(3)]
}

fn texel_coords(tex: &Texture, c: &[i64; 4]) -> (i64, i64, i64, u32) {
    match tex.dim {
        5 => (c[0], 0, 0, 0),
        0 => (c[0], 0, 0, c[1].max(0) as u32),
        3 => (c[0], c[1], 0, c[2].clamp(0, 5) as u32),
        2 => {
            if tex.layers > 1 {
                (c[0], c[1], 0, c[2].max(0) as u32)
            } else {
                (c[0], c[1], c[2], 0)
            }
        }
        _ => (c[0], c[1], c[2], 0),
    }
}

fn img_op(env: &mut Env, acts: &[Activation], opcode: u32, o: &[u32]) -> Result<Option<Val>, ()> {
    let getv = |id: u32| -> Result<Val, ()> {
        env.regs
            .get(id as usize)
            .and_then(|o| o.as_ref())
            .cloned()
            .or_else(|| env.m.consts.get(&id).cloned())
            .ok_or(())
    };
    let result_kind = elem_kind(env.m, o[0]);
    let to_result = |vals: [Scalar; 4]| -> Val {
        let n = env.m.scalar_count(o[0]).max(1);
        let v: Vec<Scalar> = vals
            .iter()
            .take(n)
            .map(|s| convert_scalar(*s, result_kind))
            .collect();
        Val {
            ty: o[0],
            v: v.into(),
            ptr: None,
        }
    };
    match opcode {
        60 => {
            // OpImageTexelPointer: type id image coordinate [sample]
            let var = img_var_of(&getv(o[2])?);
            let tex = env.textures.get(&var).ok_or(())?.clone();
            let coord = val_i(&getv(o[3])?);
            let sample = if o.len() > 4 {
                getv(o[4])?.v.first().map_or(0, |s| s.u() as u32)
            } else {
                0
            };
            let (x, y, z, layer) = texel_coords(&tex, &coord);
            let off = texel_offset(&tex, 0, layer, sample, x, y, z);
            let elem = env.m.pointee(o[0]).unwrap_or(o[0]);
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::new(),
                ptr: Some(Ptr {
                    var,
                    frame: TEXEL_FRAME,
                    off,
                    elem,
                }),
            }))
        }
        86 => {
            // OpSampledImage: type id image sampler
            let im = getv(o[2])?;
            let sa = getv(o[3])?;
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::from_slice(&[
                    Scalar::U(u64::from(img_var_of(&im))),
                    Scalar::U(u64::from(img_var_of(&sa))),
                ]),
                ptr: None,
            }))
        }
        100 => {
            // OpImage: type id image
            let im = getv(o[2])?;
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::from_slice(&[Scalar::U(u64::from(img_var_of(&im))), Scalar::U(0)]),
                ptr: None,
            }))
        }
        87 | 88 | 89 | 90 | 91 | 92 | 93 | 94 | 305 | 306 | 307 | 308 | 309 | 310 | 311 | 312 => {
            let sampled = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&sampled)).ok_or(())?.clone();
            let samp_id = if sampled.v.len() > 1 && sampled.v[1].u() != 0 {
                sampled.v[1].u() as u32
            } else {
                img_var_of(&sampled)
            };
            let samp = env.samplers.get(&samp_id).cloned().unwrap_or_default();
            let mut coord = val_f(&getv(o[3])?);
            if matches!(opcode, 91 | 92 | 93 | 94 | 309 | 310 | 311 | 312) && coord[3] != 0.0 {
                let w = coord[3];
                coord = [coord[0] / w, coord[1] / w, coord[2] / w, 1.0];
            }
            let operands = parse_img_operands(env, acts, o, 4);
            let lod = match operands.lod {
                Some(l) => l,
                None => {
                    // Implicit LOD from screen-space derivatives of the coordinate.
                    let implicit = matches!(opcode, 87 | 89 | 91 | 93 | 305 | 307 | 309 | 311);
                    if implicit {
                        if let Some((dx, dy)) =
                            acts.last().and_then(|a| a.derivs.get(&o[3]).cloned())
                        {
                            let lv0 = tex.levels.first().copied().unwrap_or(Level {
                                w: 1,
                                h: 1,
                                d: 1,
                                off: 0,
                            });
                            let (tw, th) = (lv0.w.max(1) as f32, lv0.h.max(1) as f32);
                            let rho = |d: &[f32]| -> f32 {
                                let (du, dv) = (
                                    d.first().copied().unwrap_or(0.0) * tw,
                                    d.get(1).copied().unwrap_or(0.0) * th,
                                );
                                sqrt_f(du * du + dv * dv)
                            };
                            let r = rho(&dx).max(rho(&dy));
                            if r > 0.0 {
                                ln_f(r) / core::f32::consts::LN_2
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    }
                }
            };
            if result_kind == 0 || result_kind == 1 {
                let mut col = sample_texture(env, &tex, &samp, coord, lod, operands.bias);
                if samp.compare_enable {
                    // Shadow sampling: coord.z is the reference depth;
                    // result = compareOp(ref, sampled depth) ? 1 : 0.
                    let pass = match samp.compare_op {
                        0 => false,
                        1 => coord[2] < col[0],
                        2 => coord[2] == col[0],
                        3 => coord[2] <= col[0],
                        4 => coord[2] > col[0],
                        5 => coord[2] != col[0],
                        6 => coord[2] >= col[0],
                        _ => true,
                    };
                    col = [if pass { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0];
                }
                if matches!(opcode, 89 | 90 | 93 | 94 | 307 | 308 | 311 | 312) {
                    col = [col[0], 0.0, 0.0, 0.0];
                }
                let vals = [
                    Scalar::F(col[0]),
                    Scalar::F(col[1]),
                    Scalar::F(col[2]),
                    Scalar::F(col[3]),
                ];
                Ok(Some(to_result(vals)))
            } else {
                let lv =
                    tex.levels[(lod.max(0.0) as usize).min(tex.levels.len().saturating_sub(1))];
                let (tw, th) = (lv.w.max(1), lv.h.max(1));
                let (mut uu, mut vv) = (coord[0], coord[1]);
                if !samp.unnormalized {
                    uu *= tw as f32;
                    vv *= th as f32;
                }
                let layer = if tex.dim == 1 && tex.layers > 1 {
                    floor_f(coord[2]).max(0.0) as u32
                } else {
                    0
                };
                let off = texel_offset(
                    &tex,
                    (lod.max(0.0) as usize).min(tex.levels.len().saturating_sub(1)),
                    layer,
                    0,
                    floor_f(uu) as i64,
                    floor_f(vv) as i64,
                    0,
                );
                let vals = texel_decode(&tex.data.borrow(), off, tex.format);
                Ok(Some(to_result(vals)))
            }
        }
        95 => {
            // OpImageFetch: type id image coordinate [operands]
            let im = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&im)).ok_or(())?.clone();
            let coord = val_i(&getv(o[3])?);
            let operands = parse_img_operands(env, acts, o, 4);
            let level = (operands.lod.unwrap_or(0.0).max(0.0) as usize)
                .min(tex.levels.len().saturating_sub(1));
            let (x, y, z, layer) = texel_coords(&tex, &coord);
            let lv = tex.levels[level];
            let vals = if x < 0
                || y < 0
                || z < 0
                || x >= lv.w as i64
                || y >= lv.h.max(1) as i64
                || z >= lv.d.max(1) as i64
            {
                [Scalar::U(0), Scalar::U(0), Scalar::U(0), Scalar::U(0)]
            } else {
                texel_decode(
                    &tex.data.borrow(),
                    texel_offset(&tex, level, layer, operands.sample, x, y, z),
                    tex.format,
                )
            };
            Ok(Some(to_result(vals)))
        }
        96 | 97 => {
            // OpImageGather / OpImageDrefGather: type id sampledImage coordinate component(literal) [operands]
            let sampled = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&sampled)).ok_or(())?.clone();
            let samp_id = if sampled.v.len() > 1 && sampled.v[1].u() != 0 {
                sampled.v[1].u() as u32
            } else {
                img_var_of(&sampled)
            };
            let samp = env.samplers.get(&samp_id).cloned().unwrap_or_default();
            let coord = val_f(&getv(o[3])?);
            // Component is an id of an integer scalar constant, not a literal.
            let comp = o
                .get(4)
                .and_then(|id| getv(*id).ok())
                .and_then(|v| v.v.first().copied())
                .map_or(0, |s| s.u() as usize);
            let lv = tex.levels[0];
            let (tw, th) = (lv.w.max(1) as i64, lv.h.max(1) as i64);
            let (ci, cj) = (
                floor_f(coord[0] * tw as f32) as i64,
                floor_f(coord[1] * th as f32) as i64,
            );
            let layer = if tex.dim == 1 && tex.layers > 1 {
                floor_f(coord[2]).max(0.0) as u32
            } else {
                0
            };
            let mut vals = [Scalar::F(0.0); 4];
            // Vulkan gather order from the floor() base texel:
            // (i,j+1), (i+1,j+1), (i+1,j), (i,j) -> x,y,z,w.
            for (k, (dx, dy)) in [(0i64, 1i64), (1, 1), (1, 0), (0, 0)]
                .into_iter()
                .enumerate()
            {
                let wi = wrap_tap(ci + dx, tw, samp.addr[0]).unwrap_or(0);
                let wj = wrap_tap(cj + dy, th, samp.addr[1]).unwrap_or(0);
                let t = fetch_texel_float(env, &tex, 0, layer, wi, wj, 0);
                vals[k] = Scalar::F(*t.get(comp.min(3)).unwrap_or(&0.0));
            }
            Ok(Some(to_result(vals)))
        }
        98 => {
            // OpImageRead: type id image coordinate [operands]
            let im = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&im)).ok_or(())?.clone();
            let coord = val_i(&getv(o[3])?);
            let operands = parse_img_operands(env, acts, o, 4);
            let level = (operands.lod.unwrap_or(0.0).max(0.0) as usize)
                .min(tex.levels.len().saturating_sub(1));
            let (x, y, z, layer) = texel_coords(&tex, &coord);
            let lv = tex.levels[level];
            let vals = if x < 0
                || y < 0
                || z < 0
                || x >= lv.w as i64
                || y >= lv.h.max(1) as i64
                || z >= lv.d.max(1) as i64
            {
                [Scalar::U(0), Scalar::U(0), Scalar::U(0), Scalar::U(0)]
            } else {
                texel_decode(
                    &tex.data.borrow(),
                    texel_offset(&tex, level, layer, operands.sample, x, y, z),
                    tex.format,
                )
            };
            Ok(Some(to_result(vals)))
        }
        99 => {
            // OpImageWrite image coordinate texel [operands]
            let im = getv(o[0])?;
            let var = img_var_of(&im);
            let tex = env.textures.get(&var).ok_or(())?.clone();
            let coord = val_i(&getv(o[1])?);
            let texel = getv(o[2])?;
            let operands = parse_img_operands(env, acts, o, 3);
            let (x, y, z, layer) = texel_coords(&tex, &coord);
            let off = texel_offset(&tex, 0, layer, operands.sample, x, y, z);
            let mut b = tex.data.borrow_mut();
            texel_encode(tex.format, &texel.v, &mut b, off);
            Ok(None)
        }
        101 => {
            let im = getv(o[2])?;
            let fmt = env.textures.get(&img_var_of(&im)).map_or(0, |t| t.format);
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::from_slice(&[Scalar::U(u64::from(fmt))]),
                ptr: None,
            }))
        }
        102 => Ok(Some(Val {
            ty: o[0],
            v: SmallVals::from_slice(&[Scalar::U(0)]),
            ptr: None,
        })),
        103 => {
            let im = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&im)).ok_or(())?.clone();
            let lod = getv(o[3])?.v.first().map_or(0.0, |s| s.f());
            let lv = tex.levels[(lod.max(0.0) as usize).min(tex.levels.len().saturating_sub(1))];
            dims_result(env, o[0], &tex, lv)
        }
        104 => {
            let im = getv(o[2])?;
            let tex = env.textures.get(&img_var_of(&im)).ok_or(())?.clone();
            let lv = tex.levels[0];
            dims_result(env, o[0], &tex, lv)
        }
        105 => Ok(Some(Val {
            ty: o[0],
            v: SmallVals::from_slice(&[Scalar::F(0.0), Scalar::F(0.0)]),
            ptr: None,
        })),
        106 => {
            let im = getv(o[2])?;
            let n = env
                .textures
                .get(&img_var_of(&im))
                .map_or(1, |t| t.levels.len());
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::from_slice(&[Scalar::U(n as u64)]),
                ptr: None,
            }))
        }
        107 => {
            let im = getv(o[2])?;
            let n = env.textures.get(&img_var_of(&im)).map_or(1, |t| t.samples);
            Ok(Some(Val {
                ty: o[0],
                v: SmallVals::from_slice(&[Scalar::U(u64::from(n))]),
                ptr: None,
            }))
        }
        _ => Err(()),
    }
}

fn dims_result(env: &Env, ty: u32, tex: &Texture, lv: Level) -> Result<Option<Val>, ()> {
    let n = env.m.scalar_count(ty);
    let all = [
        lv.w,
        lv.h,
        if tex.dim == 0 || tex.dim == 5 {
            tex.layers
        } else if tex.layers > 1 && tex.dim == 2 {
            tex.layers
        } else {
            lv.d
        },
        tex.layers,
    ];
    let mut v = Vec::new();
    for i in 0..n.max(1) {
        v.push(Scalar::U(u64::from(*all.get(i).unwrap_or(&1))));
    }
    Ok(Some(Val {
        ty,
        v: v.into(),
        ptr: None,
    }))
}

fn jump(fun: &Function, pc: &mut usize, label: u32, cur: &mut u32) -> Result<(), ()> {
    let at = fun.labels.get(&label).copied().ok_or(())?;
    let _ = cur;
    *pc = at;
    Ok(())
}

fn type_id_of(m: &Module, _t: &Type) -> u32 {
    let _ = m;
    0
}

/// Offset and child type for one access-chain step from `cur_ty` at element `idx`.
/// Arith result kind: 0 = int/bool, 1 = float32, 2 = float64 (scalar or vector).
fn result_kind(m: &Module, ty: u32) -> u8 {
    match m.types.get(&ty) {
        Some(Type::Float { bits: 64 }) => 2,
        Some(Type::Float { .. }) => 1,
        Some(Type::Vector { elem, .. }) => match m.types.get(elem) {
            Some(Type::Float { bits: 64 }) => 2,
            Some(Type::Float { .. }) => 1,
            _ => 0,
        },
        _ => 0,
    }
}

/// Parse-time predecode per instruction: arith result kind, constant operands,
/// and constant access-chain prefixes. Types/constants/globals precede
/// functions in valid SPIR-V, so everything needed is known here; anything
/// unresolved simply falls back to the runtime paths.
fn enrich_function(m: &Module, fun: &mut Function) {
    for ins in fun.instrs.iter_mut() {
        let ty0 = ins.ops.first().copied().unwrap_or(0);
        ins.kind = if ins.op == 61 {
            if matches!(m.types.get(&ty0), Some(Type::Pointer { .. })) {
                1
            } else {
                0
            }
        } else {
            result_kind(m, ty0)
        };
        if ins.op == 249 && ins.ops.len() >= 1 {
            if let Some(&at) = fun.labels.get(&ins.ops[0]) {
                ins.branch.0 = at as u32;
            }
        }
        if ins.op == 250 && ins.ops.len() >= 3 {
            if let Some(&at) = fun.labels.get(&ins.ops[1]) {
                ins.branch.0 = at as u32;
            }
            if let Some(&at) = fun.labels.get(&ins.ops[2]) {
                ins.branch.1 = at as u32;
            }
        }
        if matches!(ins.op, 65 | 66 | 67 | 70) && ins.ops.len() >= 3 {
            let res_ty = ins.ops[0];
            let base_id = ins.ops[2];
            if let Some(binfo) = m.vars.get(&base_id) {
                let start = if ins.op == 67 || ins.op == 70 { 4 } else { 3 };
                let mut cur_ty = binfo.pointee;
                let mut off = 0usize;
                let mut n = 0usize;
                for pos in start..ins.ops.len() {
                    let Some(cv) = m.consts.get(&ins.ops[pos]) else {
                        break;
                    };
                    let Some(s0) = cv.v.first() else { break };
                    let Some((noff, nty)) = offset_index(m, cur_ty, s0.i(), off) else {
                        break;
                    };
                    off = noff;
                    cur_ty = nty;
                    n += 1;
                }
                if n > 0 {
                    let elem_ty = m.pointee(res_ty).unwrap_or(cur_ty);
                    ins.chain = Some((off, cur_ty, elem_ty, n));
                }
            }
        }
    }
}

fn offset_index(m: &Module, cur_ty: u32, idx: i64, off: usize) -> Option<(usize, u32)> {
    match m.types.get(&cur_ty)? {
        Type::Struct(ms) => {
            let i = idx as usize;
            let mt = *ms.get(i)?;
            Some((off + m.struct_member_offset(cur_ty, i as u32), mt))
        }
        Type::Array { elem, .. } => Some((
            off + (idx as usize) * m.array_stride(*elem, Some(cur_ty)),
            *elem,
        )),
        Type::RuntimeArray { elem } => Some((
            off + (idx as usize) * m.array_stride(*elem, Some(cur_ty)),
            *elem,
        )),
        Type::Vector { elem, .. } => Some((off + (idx as usize) * m.size_of(*elem), *elem)),
        Type::Matrix { col, count } => {
            let (col, count) = (*col, *count);
            let stride = m.matrix_col_stride_ty(&Type::Matrix { col, count });
            Some((off + (idx as usize) * stride, col))
        }
        _ => None,
    }
}

fn extract_type(m: &Module, ty: u32, ix: usize) -> Option<u32> {
    match m.types.get(&ty)? {
        Type::Struct(ms) => ms.get(ix).copied(),
        Type::Array { elem, .. } | Type::RuntimeArray { elem } => Some(*elem),
        Type::Vector { elem, .. } => Some(*elem),
        Type::Matrix { col, .. } => Some(*col),
        _ => None,
    }
}

/// Flat scalar offset (and count) of the element addressed by `path` inside a flattened value.
fn flat_offset(m: &Module, ty: u32, path: &[usize], _first: usize) -> Option<(usize, usize)> {
    let mut off = 0usize;
    let mut cur = ty;
    for &ix in path {
        match m.types.get(&cur)?.clone() {
            Type::Struct(ms) => {
                let mt = *ms.get(ix)?;
                for (i, prev) in ms.iter().enumerate() {
                    if i < ix {
                        off += m.scalar_count(*prev);
                    }
                }
                let _ = mt;
                cur = extract_type(m, cur, ix)?;
            }
            Type::Array { elem, .. } | Type::RuntimeArray { elem } => {
                off += ix * m.scalar_count(elem);
                cur = elem;
            }
            Type::Vector { elem, .. } => {
                off += ix * m.scalar_count(elem);
                cur = elem;
            }
            Type::Matrix { col, .. } => {
                off += ix * m.scalar_count(col);
                cur = col;
            }
            _ => return None,
        }
    }
    Some((off, m.scalar_count(cur)))
}

fn ext_inst(env: &Env, acts: &[Activation], o: &[u32]) -> Result<Val, ()> {
    // o: result type, result id, set id, instruction, operands...
    let inst = o[3];
    let getv = |id: &u32| {
        env.regs
            .get(*id as usize)
            .and_then(|o| o.as_ref())
            .cloned()
            .or_else(|| env.m.consts.get(id).cloned())
    };
    let a = getv(&o[4]).ok_or(())?;
    let b = o.get(5).and_then(getv);
    let c = o.get(6).and_then(getv);
    let fa = |v: &Val, i: usize| v.v.get(i).map_or(0.0f32, |s| s.f());
    let mut out = SmallVals::new();
    let push_f = |out: &mut SmallVals, v: &Val, f: &dyn Fn(f32) -> f32| {
        for s in &v.v {
            out.push(Scalar::F(f(s.f())));
        }
    };
    match inst {
        4 => push_f(&mut out, &a, &|x| x.abs()),
        5 => {
            for s in &a.v {
                out.push(Scalar::I(s.i().abs()))
            }
        }
        6 => push_f(&mut out, &a, &|x| {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }),
        7 => {
            for s in &a.v {
                out.push(Scalar::I(match s.i() {
                    v if v > 0 => 1,
                    v if v < 0 => -1,
                    _ => 0,
                }))
            }
        }
        8 => push_f(&mut out, &a, &|x| floor_f(x)),
        9 => push_f(&mut out, &a, &|x| ceil_f(x)),
        3 => push_f(&mut out, &a, &|x| trunc_f(x)),
        1 => push_f(&mut out, &a, &|x| round_f(x)),
        10 => push_f(&mut out, &a, &|x| x - floor_f(x)),
        11 => push_f(&mut out, &a, &|x| x * (core::f32::consts::PI / 180.0)),
        12 => push_f(&mut out, &a, &|x| x * (180.0 / core::f32::consts::PI)),
        13 => {
            for s in &a.v {
                out.push(Scalar::F(sin_f(s.f())))
            }
        }
        14 => {
            for s in &a.v {
                out.push(Scalar::F(cos_f(s.f())))
            }
        }
        15 => {
            for s in &a.v {
                out.push(Scalar::F(sin_f(s.f()) / cos_f(s.f())))
            }
        }
        16 => {
            for s in &a.v {
                out.push(Scalar::F(asin_f(s.f().clamp(-1.0, 1.0))))
            }
        }
        17 => {
            for s in &a.v {
                out.push(Scalar::F(
                    core::f32::consts::PI / 2.0 - asin_f(s.f().clamp(-1.0, 1.0)),
                ))
            }
        }
        18 => {
            for s in &a.v {
                out.push(Scalar::F(atan_f(s.f())))
            }
        }
        25 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::F(atan2_f(fa(&a, i), fa(&y, i))));
            }
        }
        26 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::F(pow_f(fa(&a, i), fa(&y, i))));
            }
        }
        27 => {
            for s in &a.v {
                out.push(Scalar::F(exp_f(s.f())))
            }
        }
        28 => {
            for s in &a.v {
                out.push(Scalar::F(ln_f(s.f())))
            }
        }
        29 => {
            for s in &a.v {
                out.push(Scalar::F(exp_f(s.f() * core::f32::consts::LN_2)))
            }
        }
        30 => {
            for s in &a.v {
                out.push(Scalar::F(ln_f(s.f()) / core::f32::consts::LN_2))
            }
        }
        31 => {
            for s in &a.v {
                out.push(Scalar::F(sqrt_f(s.f())))
            }
        }
        32 => {
            for s in &a.v {
                out.push(Scalar::F(1.0 / sqrt_f(s.f())))
            }
        }
        37 | 40 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                let (x, yv) = (fa(&a, i), fa(&y, i));
                out.push(Scalar::F(if inst == 37 { x.min(yv) } else { x.max(yv) }));
            }
        }
        38 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::U(a.v[i].u().min(y.v.get(i).map_or(0, |s| s.u()))));
            }
        }
        39 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::I(a.v[i].i().min(y.v.get(i).map_or(0, |s| s.i()))));
            }
        }
        41 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::U(a.v[i].u().max(y.v.get(i).map_or(0, |s| s.u()))));
            }
        }
        42 => {
            let y = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::I(a.v[i].i().max(y.v.get(i).map_or(0, |s| s.i()))));
            }
        }
        43 | 44 | 45 => {
            let lo = b.ok_or(())?;
            let hi = c.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(match inst {
                    43 => Scalar::F(fa(&a, i).clamp(fa(&lo, i), fa(&hi, i))),
                    44 => Scalar::U(a.v[i].u().clamp(
                        lo.v.get(i).map_or(0, |s| s.u()),
                        hi.v.get(i).map_or(0, |s| s.u()),
                    )),
                    _ => Scalar::I(a.v[i].i().clamp(
                        lo.v.get(i).map_or(0, |s| s.i()),
                        hi.v.get(i).map_or(0, |s| s.i()),
                    )),
                });
            }
        }
        46 => {
            let y = b.ok_or(())?;
            let t = c.ok_or(())?;
            for i in 0..a.v.len() {
                let (x, yv, tv) = (fa(&a, i), fa(&y, i), fa(&t, i));
                out.push(Scalar::F(x + (yv - x) * tv));
            }
        }
        48 => {
            let edge = b.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::F(if fa(&edge, i) <= fa(&a, i) { 1.0 } else { 0.0 }));
            }
        }
        49 => {
            let e0 = b.ok_or(())?;
            let e1 = c.ok_or(())?;
            for i in 0..a.v.len() {
                let t = ((fa(&a, i) - fa(&e0, i)) / (fa(&e1, i) - fa(&e0, i))).clamp(0.0, 1.0);
                out.push(Scalar::F(t * t * (3.0 - 2.0 * t)));
            }
        }
        50 => {
            let y = b.ok_or(())?;
            let z = c.ok_or(())?;
            for i in 0..a.v.len() {
                out.push(Scalar::F(fa(&a, i) * fa(&y, i) + fa(&z, i)));
            }
        }
        66 => {
            // Length(vec)
            let mut s2 = 0.0f32;
            for sc in &a.v {
                s2 += sc.f() * sc.f();
            }
            out.push(Scalar::F(sqrt_f(s2)));
        }
        67 => {
            let y = b.ok_or(())?;
            let mut s2 = 0.0f32;
            for i in 0..a.v.len() {
                let d = fa(&a, i) - fa(&y, i);
                s2 += d * d;
            }
            out.push(Scalar::F(sqrt_f(s2)));
        }
        68 => {
            // Cross(vec3, vec3)
            let y = b.ok_or(())?;
            out.push(Scalar::F(fa(&a, 1) * fa(&y, 2) - fa(&a, 2) * fa(&y, 1)));
            out.push(Scalar::F(fa(&a, 2) * fa(&y, 0) - fa(&a, 0) * fa(&y, 2)));
            out.push(Scalar::F(fa(&a, 0) * fa(&y, 1) - fa(&a, 1) * fa(&y, 0)));
        }
        69 => {
            // Normalize(vec)
            let mut s2 = 0.0f32;
            for sc in &a.v {
                s2 += sc.f() * sc.f();
            }
            let inv = 1.0 / sqrt_f(s2).max(1e-30);
            for sc in &a.v {
                out.push(Scalar::F(sc.f() * inv));
            }
        }
        73 => {
            for s in &a.v {
                out.push(Scalar::U(s.u().trailing_zeros() as u64));
            }
        }
        74 => {
            for s in &a.v {
                let v = s.i();
                out.push(Scalar::U(if v == 0 {
                    31
                } else {
                    (31 - (v.unsigned_abs().leading_zeros() as i64 - 0) as u64) as u64
                }));
            }
        }
        75 => {
            for s in &a.v {
                out.push(Scalar::U(s.u().leading_zeros() as u64));
            }
        }
        _ => return Err(()),
    }
    let _ = env;
    Ok(Val {
        ty: o[0],
        v: out.into(),
        ptr: None,
    })
}

fn sin_f(x: f32) -> f32 {
    let two_pi = 2.0 * core::f32::consts::PI;
    let mut x = x % two_pi;
    if x > core::f32::consts::PI {
        x -= two_pi;
    } else if x < -core::f32::consts::PI {
        x += two_pi;
    }
    let x2 = x * x;
    let (mut term, mut sum) = (x, x);
    for n in 1..8u32 {
        term *= -x2 / ((2 * n * (2 * n + 1)) as f32);
        sum += term;
    }
    sum
}
fn cos_f(x: f32) -> f32 {
    sin_f(x + core::f32::consts::PI / 2.0)
}

/// `floor` (core has no f32 rounding methods).
fn floor_f(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    let i = x as i64 as f32;
    if x < 0.0 && i != x {
        i - 1.0
    } else {
        i
    }
}
/// `ceil`.
fn ceil_f(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    let i = x as i64 as f32;
    if x > 0.0 && i != x {
        i + 1.0
    } else {
        i
    }
}
/// `trunc`.
fn trunc_f(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    x as i64 as f32
}
/// Round half away from zero.
fn round_f(x: f32) -> f32 {
    if x >= 0.0 {
        floor_f(x + 0.5)
    } else {
        ceil_f(x - 0.5)
    }
}
/// Square root (bit-hack seed + Newton steps).
fn sqrt_f(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut g = f32::from_bits((x.to_bits() >> 1) + 0x1f80_0000);
    for _ in 0..5 {
        g = 0.5 * (g + x / g);
    }
    g
}
/// `exp` via range reduction + Taylor.
pub(crate) fn exp_f(x: f32) -> f32 {
    if x < -87.0 {
        return 0.0;
    }
    if x > 87.0 {
        return f32::INFINITY;
    }
    let ln2_hi = 0.6931471824645996f32;
    let ln2_lo = -1.9046542e-9f32;
    let k = round_f(x / core::f32::consts::LN_2) as i32;
    let r = x - k as f32 * ln2_hi - k as f32 * ln2_lo;
    let (mut term, mut sum) = (1.0f32, 1.0f32);
    for n in 1..14 {
        term *= r / n as f32;
        sum += term;
    }
    // |x| <= 87 above, so k is within [-126, 126] and the power of two is a normal float.
    sum * f32::from_bits(((k + 127) as u32) << 23)
}
/// Natural log via exponent reduction + atanh series.
pub(crate) fn ln_f(x: f32) -> f32 {
    if x <= 0.0 {
        return f32::NAN;
    }
    let bits = x.to_bits();
    let mut k = ((bits >> 23) & 0xff) as i32 - 127;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > core::f32::consts::SQRT_2 {
        m *= 0.5;
        k += 1;
    }
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let (mut term, mut sum) = (t, t);
    for n in 1..16u32 {
        term *= t2;
        sum += term / (2 * n + 1) as f32;
    }
    k as f32 * core::f32::consts::LN_2 + 2.0 * sum
}
/// `pow(x, y)`.
pub(crate) fn pow_f(x: f32, y: f32) -> f32 {
    if y == 0.0 {
        return 1.0;
    }
    if x < 0.0 {
        return f32::NAN;
    }
    exp_f(y * ln_f(x))
}
/// `atan` via argument halving + Taylor.
fn atan_f(x: f32) -> f32 {
    if x != x {
        return x;
    }
    let neg = x < 0.0;
    let mut v = x.abs();
    let mut add = 0.0f32;
    if v > 1.0 {
        add = core::f32::consts::PI / 2.0;
        v = 1.0 / v;
    }
    let mut scale = 1.0f32;
    for _ in 0..3 {
        v = v / (1.0 + sqrt_f(1.0 + v * v));
        scale *= 2.0;
    }
    let v2 = v * v;
    let (mut term, mut sum) = (v, v);
    for n in 1..12u32 {
        term *= -v2;
        sum += term / (2 * n + 1) as f32;
    }
    let r = add + scale * sum;
    if neg {
        -r
    } else {
        r
    }
}
/// `asin`.
fn asin_f(x: f32) -> f32 {
    atan_f(x / sqrt_f((1.0 - x * x).max(0.0)))
}
/// `atan2(y, x)`.
fn atan2_f(y: f32, x: f32) -> f32 {
    if x > 0.0 {
        atan_f(y / x)
    } else if x < 0.0 {
        if y >= 0.0 {
            atan_f(y / x) + core::f32::consts::PI
        } else {
            atan_f(y / x) - core::f32::consts::PI
        }
    } else if y > 0.0 {
        core::f32::consts::PI / 2.0
    } else if y < 0.0 {
        -core::f32::consts::PI / 2.0
    } else {
        0.0
    }
}

/// Derivative propagation for float arithmetic: (dFdx, dFdy) of a result from its
/// operands' derivatives using the usual dual-number rules per component.
fn propagate_deriv(
    m: &Module,
    regs: &[Option<Val>],
    acts: &[Activation],
    op: u32,
    o: &[u32],
    result: &Val,
) -> Option<(Vec<f32>, Vec<f32>)> {
    let act = acts.last()?;
    let getd = |id: u32| -> Option<(Vec<f32>, Vec<f32>)> { act.derivs.get(&id).cloned() };
    let getv = |id: u32| -> Option<Val> {
        regs.get(id as usize)
            .and_then(|o| o.as_ref())
            .cloned()
            .or_else(|| m.consts.get(&id).cloned())
    };
    let n = result.v.len().max(1);
    let pad = |xs: &[f32]| -> Vec<f32> {
        let mut v: Vec<f32> = xs.iter().copied().collect();
        v.resize(n, 0.0);
        v
    };
    let zeros = || (alloc::vec![0.0f32; n], alloc::vec![0.0f32; n]);
    match op {
        127 => {
            // FNegate
            let (dx, dy) = getd(o[2])?;
            Some((
                pad(&dx.iter().map(|x| -x).collect::<Vec<_>>()),
                pad(&dy.iter().map(|x| -x).collect::<Vec<_>>()),
            ))
        }
        129 | 131 => {
            // FAdd / FSub
            let (ax, ay) = getd(o[2]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            let (bx, by) = getd(o[3]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            if act.derivs.get(&o[2]).is_none() && act.derivs.get(&o[3]).is_none() && o.len() > 3 {
                return None;
            }
            let s = if op == 129 { 1.0f32 } else { -1.0f32 };
            Some((
                (0..n)
                    .map(|i| {
                        ax.get(i).copied().unwrap_or(0.0) + s * bx.get(i).copied().unwrap_or(0.0)
                    })
                    .collect(),
                (0..n)
                    .map(|i| {
                        ay.get(i).copied().unwrap_or(0.0) + s * by.get(i).copied().unwrap_or(0.0)
                    })
                    .collect(),
            ))
        }
        133 => {
            // FMul
            let a = getv(o[2])?;
            let b = getv(o[3])?;
            let (ax, ay) = getd(o[2]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            let (bx, by) = getd(o[3]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            if act.derivs.get(&o[2]).is_none() && act.derivs.get(&o[3]).is_none() {
                return None;
            }
            Some((
                (0..n)
                    .map(|i| {
                        ax.get(i).copied().unwrap_or(0.0) * b.v.get(i).map_or(0.0, |s| s.f())
                            + a.v.get(i).map_or(0.0, |s| s.f()) * bx.get(i).copied().unwrap_or(0.0)
                    })
                    .collect(),
                (0..n)
                    .map(|i| {
                        ay.get(i).copied().unwrap_or(0.0) * b.v.get(i).map_or(0.0, |s| s.f())
                            + a.v.get(i).map_or(0.0, |s| s.f()) * by.get(i).copied().unwrap_or(0.0)
                    })
                    .collect(),
            ))
        }
        136 => {
            // FDiv
            let a = getv(o[2])?;
            let b = getv(o[3])?;
            let (ax, ay) = getd(o[2]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            let (bx, by) = getd(o[3]).unwrap_or((alloc::vec![0.0; n], alloc::vec![0.0; n]));
            if act.derivs.get(&o[2]).is_none() && act.derivs.get(&o[3]).is_none() {
                return None;
            }
            let div = |num: f32, den: f32| if den != 0.0 { num / den } else { 0.0 };
            Some((
                (0..n)
                    .map(|i| {
                        let (av, bv) = (
                            a.v.get(i).map_or(0.0, |s| s.f()),
                            b.v.get(i).map_or(0.0, |s| s.f()),
                        );
                        div(
                            ax.get(i).copied().unwrap_or(0.0) * bv
                                - av * bx.get(i).copied().unwrap_or(0.0),
                            bv * bv,
                        )
                    })
                    .collect(),
                (0..n)
                    .map(|i| {
                        let (av, bv) = (
                            a.v.get(i).map_or(0.0, |s| s.f()),
                            b.v.get(i).map_or(0.0, |s| s.f()),
                        );
                        div(
                            ay.get(i).copied().unwrap_or(0.0) * bv
                                - av * by.get(i).copied().unwrap_or(0.0),
                            bv * bv,
                        )
                    })
                    .collect(),
            ))
        }
        142 | 143 => {
            // VectorTimesScalar / MatrixTimesScalar: scale derivatives by the scalar.
            let (dx, dy) = getd(o[2])?;
            let s = getv(o[3])
                .and_then(|v| v.v.first().map(|x| x.f()))
                .unwrap_or(0.0);
            let _ = zeros();
            Some((
                pad(&dx.iter().map(|x| x * s).collect::<Vec<_>>()),
                pad(&dy.iter().map(|x| x * s).collect::<Vec<_>>()),
            ))
        }
        111 | 112 | 115 => {
            // ConvertSToF / ConvertUToF / FConvert: passthrough.
            let (dx, dy) = getd(o[2])?;
            Some((pad(&dx), pad(&dy)))
        }
        _ => None,
    }
}

fn ptr_mem_off(env: &Env, acts: &[Activation], ptr: &Ptr) -> Option<(Mem, usize)> {
    if ptr.frame == PHYS_FRAME {
        return env.resolve_phys(ptr.off as u64);
    }
    if ptr.frame == TEXEL_FRAME {
        return env
            .textures
            .get(&ptr.var)
            .map(|t| (t.data.clone(), ptr.off));
    }
    let mut env2 = Env {
        m: env.m,
        globals: env.globals.clone(),
        discarded: false,
        textures: env.textures.clone(),
        samplers: env.samplers.clone(),
        deriv_src: env.deriv_src.clone(),
        phys: env.phys.clone(),
        emitted: Vec::new(),
        cur_emit: Vec::new(),
        last_arr_idx: BTreeMap::new(),
        ptr_vars: env.ptr_vars.clone(),
        accels: env.accels.clone(),
        rt: env.rt.clone(),
        template: env.template.clone(),
        rayqueries: BTreeMap::new(),
        reports: Vec::new(),
        last_op: 0,
        mesh_launch: None,
        mesh_outputs: None,
        mesh_payload: None,
        steps: 0,
        depth: 0,
        next_frame: 1,
        regs: Vec::new(),
    };
    let mem = env2.mem_for(acts, ptr)?;
    Some((mem, ptr.off))
}

fn coop_dims(m: &Module, ty: u32) -> Option<(u32, usize, usize)> {
    match m.type_info(ty) {
        Some(Type::CoopMatrix { comp, rows, cols }) => {
            Some((*comp, m.coop_dim(*rows), m.coop_dim(*cols)))
        }
        _ => None,
    }
}

fn rq_commit(state: &mut RqState, hit: RqHit) {
    let closer = match &state.committed {
        None => true,
        Some(c) => hit.t < c.t,
    };
    if closer {
        state.committed = Some(hit);
    }
}

fn payload_var(module: &Module, storage: u32) -> Option<u32> {
    module
        .vars()
        .iter()
        .find(|(_, info)| info.storage == storage)
        .map(|(v, _)| *v)
}

fn run_rt_stage(
    env: &Env,
    module: &Module,
    model: u32,
    hit: Option<&RqHit>,
    origin: [f32; 3],
    dir: [f32; 3],
    tmin: f32,
    tmax: f32,
    flags: u32,
    payload: &mut Vec<u8>,
) -> Result<(bool, Vec<RtReport>), ()> {
    run_stage(
        env, module, model, hit, origin, dir, tmin, tmax, flags, payload, None,
    )
}

/// Runs an intersection shader on box candidate `hit`; returns its accepted reports.
fn run_isect_stage(
    env: &Env,
    module: &Module,
    hit: &RqHit,
    isect: Rc<Isect>,
    origin: [f32; 3],
    dir: [f32; 3],
    tmin: f32,
    tmax: f32,
    flags: u32,
) -> Result<(bool, Vec<RtReport>), ()> {
    let mut no_payload = Vec::new();
    run_stage(
        env,
        module,
        5314,
        Some(hit),
        origin,
        dir,
        tmin,
        tmax,
        flags,
        &mut no_payload,
        Some(isect),
    )
}

fn run_stage(
    env: &Env,
    module: &Module,
    model: u32,
    hit: Option<&RqHit>,
    origin: [f32; 3],
    dir: [f32; 3],
    tmin: f32,
    tmax: f32,
    flags: u32,
    payload: &mut Vec<u8>,
    isect: Option<Rc<Isect>>,
) -> Result<(bool, Vec<RtReport>), ()> {
    let mut sctx = env.template.clone();
    sctx.inputs.clear();
    sctx.input_bytes.clear();
    if let Some(pv) = payload_var(module, 5342) {
        sctx.input_bytes.insert(pv, payload.clone());
    }
    if let Some(h) = hit {
        if let Some(hv) = payload_var(module, 5339) {
            let mut b = Vec::new();
            match &h.attrs {
                Some(a) => b.extend_from_slice(a),
                None => {
                    b.extend_from_slice(&h.bary[0].to_le_bytes());
                    b.extend_from_slice(&h.bary[1].to_le_bytes());
                }
            }
            b.resize(
                module
                    .size_of(module.vars().get(&hv).map_or(0, |i| i.pointee))
                    .max(8),
                0,
            );
            sctx.input_bytes.insert(hv, b);
        }
        sctx.instance_custom = h.custom;
        sctx.hit_t = h.t;
        sctx.hit_kind = if h.aabb {
            h.kind
        } else if h.front {
            0xfe
        } else {
            0xff
        };
        sctx.ray_geom_index = h.geom;
        sctx.obj_ray_origin = h.obj_origin;
        sctx.obj_ray_dir = h.obj_dir;
        sctx.obj_to_world = h.o2w;
        sctx.world_to_obj = h.w2o;
    }
    sctx.ray_origin = origin;
    sctx.ray_dir = dir;
    sctx.ray_tmin = tmin;
    // In any-hit/closest-hit, gl_RayTmaxEXT is the hit distance.
    sctx.ray_tmax = match (model, hit) {
        (5315 | 5316, Some(h)) => h.t,
        _ => tmax,
    };
    sctx.incoming_flags = flags;
    sctx.isect = isect;
    // run() moves the maps out of its ctx; refill from this Env (whose maps
    // came from the original ctx) for the nested stage run.
    sctx.textures = env.textures.clone();
    sctx.samplers = env.samplers.clone();
    sctx.phys = env.phys.clone();
    sctx.accels = env.accels.clone();
    sctx.rt = env.rt.clone();
    sctx.derivatives = (*env.deriv_src).clone();
    let (outcome, discarded) = run(module, model, sctx)?;
    if let Some(pv) = payload_var(module, 5342) {
        if let Some(mem) = outcome.mem.get(&pv) {
            *payload = mem.borrow().clone();
        }
    }
    Ok((discarded, outcome.reports))
}

fn trace_ray_exec(
    env: &mut Env,
    acts: &[Activation],
    accel_val: &Val,
    flags: u32,
    cull_mask: u32,
    miss_idx: u32,
    origin: [f32; 3],
    dir: [f32; 3],
    tmin: f32,
    tmax: f32,
    payload_ptr: &Ptr,
) -> Result<(), ()> {
    let rt = env.rt.clone().ok_or(())?;
    let accel = env.accels.get(&img_var_of(accel_val)).cloned().ok_or(())?;
    let mut hits = trace_hits(&accel, origin, dir, tmin, tmax, flags, cull_mask);
    let (pmem, poff) = ptr_mem_off(env, acts, payload_ptr).ok_or(())?;
    let psz = env.m.size_of(payload_ptr.elem).max(4);
    let mut payload: Vec<u8> = {
        let b = pmem.borrow();
        if poff + psz <= b.len() {
            b[poff..poff + psz].to_vec()
        } else {
            alloc::vec![0u8; psz]
        }
    };
    // Hits arrive sorted by entry distance. Triangles are candidates as-is;
    // an AABB yields the hits its intersection shader reports (none without
    // one). Non-opaque candidates go through any-hit; the closest survivor
    // wins. A box entered beyond the current closest hit cannot hold a nearer
    // one, which bounds the walk.
    let mut closest: Option<RqHit> = None;
    let mut closest_group: Option<RtHitGroup> = None;
    for hit in hits.iter_mut() {
        if closest.as_ref().is_some_and(|c| hit.t > c.t) {
            break;
        }
        let Some(&(_kind, gidx)) = rt.hit_sbt.get(hit.sbt as usize) else {
            continue;
        };
        let Some(group) = rt.hits.get(gidx as usize).cloned() else {
            continue;
        };
        let cands: Vec<RqHit> = if hit.aabb {
            let Some(imod) = &group.intersection else {
                continue;
            };
            let limit = closest.as_ref().map_or(tmax, |c| c.t);
            let isect = Rc::new(Isect {
                hit: hit.clone(),
                anyhit: group.anyhit.clone(),
                payload: RefCell::new(payload.clone()),
            });
            let (_, reports) = run_isect_stage(
                env,
                imod,
                hit,
                isect.clone(),
                origin,
                dir,
                tmin,
                limit,
                flags,
            )?;
            payload = isect.payload.take();
            reports
                .into_iter()
                .map(|r| RqHit {
                    t: r.t,
                    kind: r.kind,
                    attrs: r.attrs,
                    ..hit.clone()
                })
                .collect()
        } else {
            alloc::vec![hit.clone()]
        };
        for cand in cands {
            if closest.as_ref().is_some_and(|c| cand.t >= c.t) {
                continue;
            }
            // Procedural candidates already passed any-hit at report time.
            if !cand.opaque && !cand.aabb {
                if let Some(amod) = &group.anyhit {
                    let (discarded, _) = run_rt_stage(
                        env,
                        amod,
                        5315,
                        Some(&cand),
                        origin,
                        dir,
                        tmin,
                        tmax,
                        flags,
                        &mut payload,
                    )?;
                    if discarded {
                        continue;
                    }
                }
            }
            closest = Some(cand);
            closest_group = Some(group.clone());
        }
        if closest.is_some() && flags & RAY_FLAG_TERMINATE_ON_FIRST_HIT != 0 {
            break;
        }
    }
    if let (Some(hit), Some(group)) = (closest, closest_group) {
        if flags & RAY_FLAG_SKIP_CLOSEST_HIT != 0 {
            // closest-hit skipped by ray flag
        } else if let Some(cmod) = &group.closest {
            let h = hit.clone();
            let _ = run_rt_stage(
                env,
                cmod,
                5316,
                Some(&h),
                origin,
                dir,
                tmin,
                tmax,
                flags,
                &mut payload,
            );
        }
    } else if let Some(&(_kind, midx)) = rt.miss_sbt.get(miss_idx as usize) {
        if let Some(mmod) = rt.miss.get(midx as usize) {
            let mmod = mmod.clone();
            let _ = run_rt_stage(
                env,
                &mmod,
                5317,
                None,
                origin,
                dir,
                tmin,
                tmax,
                flags,
                &mut payload,
            );
        }
    }
    {
        let mut b = pmem.borrow_mut();
        if b.len() < poff + psz {
            b.resize(poff + psz, 0);
        }
        let n = payload.len().min(psz);
        b[poff..poff + n].copy_from_slice(&payload[..n]);
    }
    Ok(())
}

fn arith(env: &mut Env, acts: &[Activation], op: u32, o: &[u32], kind: u8) -> Result<Val, ()> {
    let _ = env;
    let m = env.m;
    let act = acts.last().ok_or(())?;
    let get = |i: usize| -> Result<Val, ()> {
        env.regs
            .get(o[i] as usize)
            .and_then(|o2| o2.as_ref())
            .cloned()
            .or_else(|| env.m.consts.get(&o[i]).cloned())
            .ok_or(())
    };
    let a = get(2)?;
    let b = if o.len() > 3 { get(3).ok() } else { None };
    let cval = if o.len() > 4 { get(4).ok() } else { None };
    let n = a.v.len();
    let bv = |i: usize| {
        b.as_ref()
            .and_then(|x| x.v.get(i).copied())
            .unwrap_or(Scalar::U(0))
    };
    let mut out = SmallVals::new();
    let is_float_result = kind != 0;
    let is_double = kind == 2;
    let fscalar = |s: Scalar| -> Scalar {
        if is_double {
            Scalar::D(s.f() as f64)
        } else {
            Scalar::F(s.f())
        }
    };
    let _ = fscalar;
    match op {
        126 => {
            // SNegate
            for s in &a.v {
                out.push(Scalar::I(-s.i()));
            }
        }
        127 => {
            // FNegate
            for s in &a.v {
                out.push(if is_double {
                    Scalar::D(-s.f() as f64)
                } else {
                    Scalar::F(-s.f())
                });
            }
        }
        128 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_add(bv(i).u())));
            }
        }
        129 => {
            for i in 0..n {
                out.push(if is_double {
                    Scalar::D(a.v[i].f() as f64 + bv(i).f() as f64)
                } else {
                    Scalar::F(a.v[i].f() + bv(i).f())
                });
            }
        }
        130 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_sub(bv(i).u())));
            }
        }
        131 => {
            for i in 0..n {
                out.push(if is_double {
                    Scalar::D(a.v[i].f() as f64 - bv(i).f() as f64)
                } else {
                    Scalar::F(a.v[i].f() - bv(i).f())
                });
            }
        }
        132 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_mul(bv(i).u())));
            }
        }
        133 => {
            for i in 0..n {
                out.push(if is_double {
                    Scalar::D(a.v[i].f() as f64 * bv(i).f() as f64)
                } else {
                    Scalar::F(a.v[i].f() * bv(i).f())
                });
            }
        }
        134 => {
            for i in 0..n {
                let d = bv(i).u();
                out.push(Scalar::U(if d == 0 { 0 } else { a.v[i].u() / d }));
            }
        }
        135 => {
            for i in 0..n {
                let d = bv(i).i();
                out.push(Scalar::I(if d == 0 {
                    0
                } else {
                    a.v[i].i().wrapping_div(d)
                }));
            }
        }
        136 => {
            for i in 0..n {
                out.push(if is_double {
                    Scalar::D(a.v[i].f() as f64 / bv(i).f() as f64)
                } else {
                    Scalar::F(a.v[i].f() / bv(i).f())
                });
            }
        }
        137 => {
            for i in 0..n {
                let d = bv(i).u();
                out.push(Scalar::U(if d == 0 { 0 } else { a.v[i].u() % d }));
            }
        }
        138 => {
            for i in 0..n {
                let d = bv(i).i();
                out.push(Scalar::I(if d == 0 {
                    0
                } else {
                    a.v[i].i().wrapping_rem(d)
                }));
            }
        }
        139 => {
            for i in 0..n {
                let (x, d) = (a.v[i].i(), bv(i).i());
                out.push(Scalar::I(if d == 0 { 0 } else { x - d * (x / d) }));
            }
        }
        140 => {
            for i in 0..n {
                out.push(if is_double {
                    Scalar::D((a.v[i].f() as f64) % (bv(i).f() as f64))
                } else {
                    Scalar::F(a.v[i].f() % bv(i).f())
                });
            }
        }
        141 => {
            for i in 0..n {
                let (x, d) = (a.v[i].f(), bv(i).f());
                out.push(Scalar::F(x - d * floor_f(x / d)));
            }
        }
        142 => {
            // OpVectorTimesScalar vec scalar
            let s = bv(0).f();
            for sc in &a.v {
                match sc {
                    Scalar::D(_) => out.push(Scalar::D(sc.f() as f64 * s as f64)),
                    _ => out.push(Scalar::F(sc.f() * s)),
                }
            }
        }
        143 => {
            let s = bv(0).f();
            for sc in &a.v {
                out.push(Scalar::F(sc.f() * s));
            }
        }
        144 => {
            // OpVectorTimesMatrix vec(n) matrix(cols x n): result(c) = sum_i vec[i]*M[c][i]
            let mat = b.ok_or(())?;
            let (cols, rows) = match m.types.get(&mat.ty) {
                Some(Type::Matrix { col, count }) => (*count as usize, m.scalar_count(*col)),
                _ => return Err(()),
            };
            for c in 0..cols {
                let mut accf = 0.0f32;
                for r in 0..rows {
                    accf += a.v.get(r).map_or(0.0, |s| s.f())
                        * mat.v.get(c * rows + r).map_or(0.0, |s| s.f());
                }
                out.push(Scalar::F(accf));
            }
        }
        145 => {
            // OpMatrixTimesVector mat(rows=cols?) vector: result(r) = sum_c M[c][r]*v[c]
            let mat = &a;
            let (cols, rows) = match m.types.get(&mat.ty.clone()) {
                Some(Type::Matrix { col, count }) => (*count as usize, m.scalar_count(*col)),
                _ => return Err(()),
            };
            let vec = b.ok_or(())?;
            for r in 0..rows {
                let mut accf = 0.0f32;
                for c in 0..cols {
                    accf += mat.v.get(c * rows + r).map_or(0.0, |s| s.f())
                        * vec.v.get(c).map_or(0.0, |s| s.f());
                }
                out.push(Scalar::F(accf));
            }
        }
        146 => {
            // OpMatrixTimesMatrix A(colsA x rows) B(colsB x colsA)
            let matb = b.ok_or(())?;
            let (acols, arows) = match m.types.get(&a.ty) {
                Some(Type::Matrix { col, count }) => (*count as usize, m.scalar_count(*col)),
                _ => return Err(()),
            };
            let (bcols, _brows) = match m.types.get(&matb.ty) {
                Some(Type::Matrix { col, count }) => (*count as usize, m.scalar_count(*col)),
                _ => return Err(()),
            };
            for bc in 0..bcols {
                for r in 0..arows {
                    let mut accf = 0.0f32;
                    for k in 0..acols {
                        accf += a.v.get(k * arows + r).map_or(0.0, |s| s.f())
                            * matb.v.get(bc * arows + k).map_or(0.0, |s| s.f());
                    }
                    out.push(Scalar::F(accf));
                }
            }
        }
        147 => {
            // OpOuterProduct vector(n) vector(m) -> matrix(m cols of n)
            let vecb = b.ok_or(())?;
            for cb in &vecb.v {
                for ca in &a.v {
                    out.push(Scalar::F(ca.f() * cb.f()));
                }
            }
        }
        148 => {
            let mut acc = 0.0f32;
            for i in 0..n {
                acc += a.v[i].f() * bv(i).f();
            }
            out.push(Scalar::F(acc));
        }
        154 => out.push(Scalar::U(if a.v.iter().any(|s| s.truthy()) {
            1
        } else {
            0
        })),
        155 => out.push(Scalar::U(
            if a.v.iter().all(|s| s.truthy()) && !a.v.is_empty() {
                1
            } else {
                0
            },
        )),
        156 => {
            for s in &a.v {
                out.push(Scalar::U(if s.f().is_nan() { 1 } else { 0 }));
            }
        }
        157 => {
            for s in &a.v {
                out.push(Scalar::U(if s.f().is_infinite() { 1 } else { 0 }));
            }
        }
        164 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() == bv(i).truthy() {
                    1
                } else {
                    0
                }));
            }
        }
        165 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() != bv(i).truthy() {
                    1
                } else {
                    0
                }));
            }
        }
        166 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() || bv(i).truthy() {
                    1
                } else {
                    0
                }));
            }
        }
        167 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() && bv(i).truthy() {
                    1
                } else {
                    0
                }));
            }
        }
        168 => {
            for s in &a.v {
                out.push(Scalar::U(if s.truthy() { 0 } else { 1 }));
            }
        }
        170 => cmp(&mut out, &a, &b, |x, y| x.u() == y.u()),
        171 => cmp(&mut out, &a, &b, |x, y| x.u() != y.u()),
        172 => cmp(&mut out, &a, &b, |x, y| x.u() > y.u()),
        173 => cmp(&mut out, &a, &b, |x, y| x.i() > y.i()),
        174 => cmp(&mut out, &a, &b, |x, y| x.u() >= y.u()),
        175 => cmp(&mut out, &a, &b, |x, y| x.i() >= y.i()),
        176 => cmp(&mut out, &a, &b, |x, y| x.u() < y.u()),
        177 => cmp(&mut out, &a, &b, |x, y| x.i() < y.i()),
        178 => cmp(&mut out, &a, &b, |x, y| x.u() <= y.u()),
        179 => cmp(&mut out, &a, &b, |x, y| x.i() <= y.i()),
        180 => cmpf(&mut out, &a, &b, |x, y| x == y),
        181 => cmpf(&mut out, &a, &b, |x, y| x == y || x.is_nan() || y.is_nan()),
        182 => cmpf(&mut out, &a, &b, |x, y| x != y),
        183 => cmpf(&mut out, &a, &b, |x, y| x != y || x.is_nan() || y.is_nan()),
        184 => cmpf(&mut out, &a, &b, |x, y| x < y),
        185 => cmpf(&mut out, &a, &b, |x, y| x < y || x.is_nan() || y.is_nan()),
        186 => cmpf(&mut out, &a, &b, |x, y| x > y),
        187 => cmpf(&mut out, &a, &b, |x, y| x > y || x.is_nan() || y.is_nan()),
        188 => cmpf(&mut out, &a, &b, |x, y| x <= y),
        189 => cmpf(&mut out, &a, &b, |x, y| x <= y || x.is_nan() || y.is_nan()),
        190 => cmpf(&mut out, &a, &b, |x, y| x >= y),
        191 => cmpf(&mut out, &a, &b, |x, y| x >= y || x.is_nan() || y.is_nan()),
        194 => {
            let sh = |s: Scalar| s.u() as u32;
            for i in 0..n {
                out.push(Scalar::U((a.v[i].u() >> sh(bv(i)).min(63)) as u64));
            }
        }
        195 => {
            for i in 0..n {
                out.push(Scalar::I(a.v[i].i() >> (bv(i).u() as u32).min(63)));
            }
        }
        196 => {
            for i in 0..n {
                out.push(Scalar::U(
                    a.v[i].u().wrapping_shl((bv(i).u() as u32).min(63)),
                ));
            }
        }
        197 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u() | bv(i).u()));
            }
        }
        198 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u() ^ bv(i).u()));
            }
        }
        199 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u() & bv(i).u()));
            }
        }
        200 => {
            for s in &a.v {
                out.push(Scalar::U(!s.u()));
            }
        }
        201 => {
            // OpBitFieldInsert base insert offset count
            let ins = b.ok_or(())?;
            let off = cval
                .as_ref()
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            let cnt = o
                .get(5)
                .and_then(|id| env.regs.get(*id as usize).and_then(|o| o.as_ref()))
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            let mask = if cnt >= 64 {
                u64::MAX
            } else if cnt == 0 {
                0
            } else {
                ((1u64 << cnt) - 1) << off
            };
            for i in 0..n {
                out.push(Scalar::U(
                    (a.v[i].u() & !mask) | ((ins.v.get(i).map_or(0, |s| s.u()) << off) & mask),
                ));
            }
        }
        202 => {
            let off = b
                .as_ref()
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            let cnt = cval
                .as_ref()
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            for s in &a.v {
                let x = s.i() << (64 - off - cnt.min(64 - off)) >> (64 - cnt);
                out.push(Scalar::I(if cnt == 0 { 0 } else { x }));
            }
        }
        203 => {
            let off = b
                .as_ref()
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            let cnt = cval
                .as_ref()
                .and_then(|v| v.v.first())
                .map_or(0, |s| s.i() as u32);
            let mask = if cnt >= 64 {
                u64::MAX
            } else if cnt == 0 {
                0
            } else {
                (1u64 << cnt) - 1
            };
            for s in &a.v {
                out.push(Scalar::U((s.u() >> off) & mask));
            }
        }
        204 => {
            for s in &a.v {
                out.push(Scalar::U(s.u().reverse_bits()));
            }
        }
        205 => {
            for s in &a.v {
                out.push(Scalar::U(s.u().count_ones() as u64));
            }
        }
        207 => {
            // OpDPdx: no derivatives in the software rasterizer; pass through.
            out.extend(a.v.iter().copied());
        }
        109 => conv(&mut out, &a, |s| Scalar::U(s.f() as u64)),
        110 => conv(&mut out, &a, |s| Scalar::I(s.f() as i64)),
        111 => conv(&mut out, &a, |s| Scalar::F(s.i() as f32)),
        112 => conv(&mut out, &a, |s| Scalar::F(s.u() as f32)),
        113 => conv(&mut out, &a, |s| Scalar::U(s.u())),
        114 => conv(&mut out, &a, |s| Scalar::I(s.i())),
        115 => conv(&mut out, &a, |s| {
            // FConvert depends on target width; approximate by the result scalar flavour.
            if is_double {
                Scalar::D(s.f() as f64)
            } else {
                Scalar::F(s.f())
            }
        }),
        124 => {
            // Bitcast: preserve bits through the float/int views.
            for s in &a.v {
                out.push(match s {
                    Scalar::F(x) => Scalar::U(u64::from(x.to_bits())),
                    Scalar::D(x) => Scalar::D(*x),
                    Scalar::U(x) => Scalar::F(f32::from_bits(*x as u32)),
                    Scalar::I(x) => Scalar::I(*x),
                });
            }
            if is_float_result {
                let mut fixed = SmallVals::new();
                for s in &out {
                    fixed.push(Scalar::F(f32::from_bits(s.u() as u32)));
                }
                out = fixed;
            }
        }
        _ => return Err(()),
    }
    let _ = is_float_result;
    Ok(Val {
        ty: o[0],
        v: out.into(),
        ptr: None,
    })
}

fn conv(out: &mut SmallVals, a: &Val, f: impl Fn(Scalar) -> Scalar) {
    for s in &a.v {
        out.push(f(*s));
    }
}
fn cmp(out: &mut SmallVals, a: &Val, b: &Option<Val>, f: impl Fn(Scalar, Scalar) -> bool) {
    for (i, s) in a.v.iter().enumerate() {
        let y = b
            .as_ref()
            .and_then(|x| x.v.get(i).copied())
            .unwrap_or(Scalar::U(0));
        out.push(Scalar::U(if f(*s, y) { 1 } else { 0 }));
    }
}
fn cmpf(out: &mut SmallVals, a: &Val, b: &Option<Val>, f: impl Fn(f32, f32) -> bool) {
    for (i, s) in a.v.iter().enumerate() {
        let y = b
            .as_ref()
            .and_then(|x| x.v.get(i).map(|v| v.f()))
            .unwrap_or(0.0);
        out.push(Scalar::U(if f(s.f(), y) { 1 } else { 0 }));
    }
}
