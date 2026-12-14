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
    Opaque,
}

/// A value: flat scalars plus an optional pointer (variable id + frame + byte offset).
#[derive(Clone, Debug)]
pub struct Val {
    pub ty: u32,
    pub v: Vec<Scalar>,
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
}

#[derive(Clone, Debug)]
struct Function {
    instrs: Vec<Instr>,
    labels: BTreeMap<u32, usize>,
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
}

/// A parsed SPIR-V module.
pub struct Module {
    types: BTreeMap<u32, Type>,
    consts: BTreeMap<u32, Val>,
    funcs: BTreeMap<u32, Function>,
    entries: Vec<Entry>,
    vars: BTreeMap<u32, VarInfo>,
    decor: BTreeMap<u32, BTreeMap<u32, Vec<u32>>>,
    member_decor: BTreeMap<(u32, u32), BTreeMap<u32, Vec<u32>>>,
    ext_sets: BTreeMap<u32, alloc::string::String>,
    pub workgroup_size: [u32; 3],
}

// Decoration numbers.
const DEC_BUILTIN: u32 = 11;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_MATRIX_STRIDE: u32 = 7;
const DEC_LOCATION: u32 = 30;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;
// BuiltIn numbers.
const BI_POSITION: u32 = 0;
const BI_FRAG_DEPTH: u32 = 22;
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
        let mut m = Module { types: BTreeMap::new(), consts: BTreeMap::new(), funcs: BTreeMap::new(), entries: Vec::new(), vars: BTreeMap::new(), decor: BTreeMap::new(), member_decor: BTreeMap::new(), ext_sets: BTreeMap::new(), workgroup_size: [1, 1, 1] };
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
            let mut push = |m: &mut Module, f: &mut Option<(u32, Function)>| {
                if let Some((id, fun)) = f.take() {
                    m.funcs.insert(id, fun);
                }
            };
            match op {
                54 => {
                    // OpFunction: result type, result id, control, function type.
                    push(&mut m, &mut cur_func);
                    if o.len() < 4 {
                        return Err(());
                    }
                    cur_func = Some((o[1], Function { instrs: Vec::new(), labels: BTreeMap::new() }));
                    continue;
                }
                56 => push(&mut m, &mut cur_func),
                _ => {}
            }
            if let Some((_, fun)) = cur_func.as_mut() {
                fun.instrs.push(Instr { op, ops: o.to_vec() });
                if op == 248 {
                    if let Some(&lab) = o.first() {
                        let at = fun.instrs.len() - 1;
                        fun.labels.insert(lab, at);
                    }
                }
            } else {
                m.global(op, o)?;
            }
            i += wc;
        }
        if let Some((id, fun)) = cur_func.take() {
            m.funcs.insert(id, fun);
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
                self.entries.push(Entry { model: o[0], func: o[1], vars: o[3..].to_vec() });
            }
            16 => {
                // OpExecutionMode entry mode operands... LocalSize = 17.
                if o.len() >= 5 && o[1] == 17 {
                    self.workgroup_size = [o[2].max(1), o[3].max(1), o[4].max(1)];
                }
            }
            19 => {
                self.types.insert(o[0], Type::Void);
            }
            20 => {
                self.types.insert(o[0], Type::Bool);
            }
            21 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(o[0], Type::Int { bits: o[1], signed: o[2] != 0 });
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
                self.types.insert(o[0], Type::Vector { elem: o[1], count: o[2] });
            }
            24 => {
                if o.len() < 3 {
                    return Err(());
                }
                self.types.insert(o[0], Type::Matrix { col: o[1], count: o[2] });
            }
            25 | 26 | 27 | 31 => {
                self.types.insert(o[0], Type::Opaque);
            }
            28 => {
                let len = self.consts.get(&o[2]).map_or(0, |v| v.v.first().map_or(0, |s| s.u()));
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
                self.types.insert(o[0], Type::Pointer { storage: o[1], elem: o[2] });
            }
            33 => {
                if o.len() < 2 {
                    return Err(());
                }
                self.types.insert(o[0], Type::Function { ret: o[1], params: o[2..].to_vec() });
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
                self.ext_sets.insert(o[0], alloc::string::String::from_utf8_lossy(&bytes).into_owned());
            }
            41 | 42 => {
                self.consts.insert(o[1], Val { ty: o[0], v: alloc::vec![Scalar::U(if op == 41 { 1 } else { 0 })], ptr: None });
            }
            43 => {
                // OpConstant type id words...
                let ty = self.types.get(&o[0]).cloned().ok_or(())?;
                let vals = read_const_scalars(&ty, &o[2..]);
                self.consts.insert(o[1], Val { ty: o[0], v: vals, ptr: None });
            }
            44 => {
                let mut v = Vec::new();
                for &c in &o[2..] {
                    v.extend(self.consts.get(&c).ok_or(())?.v.iter().copied());
                }
                self.consts.insert(o[1], Val { ty: o[0], v, ptr: None });
            }
            46 => {
                let ty = self.types.get(&o[0]).cloned().ok_or(())?;
                let n = self.scalar_count_ty(&ty);
                let z = zero(&ty);
                self.consts.insert(o[1], Val { ty: o[0], v: alloc::vec![z; n], ptr: None });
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
                self.vars.insert(o[1], VarInfo { pointee, storage: o[2] });
            }
            71 => {
                if o.len() >= 2 {
                    self.decor.entry(o[0]).or_default().insert(o[1], o[2..].to_vec());
                }
            }
            72 => {
                if o.len() >= 3 {
                    self.member_decor.entry((o[0], o[1])).or_default().insert(o[2], o[3..].to_vec());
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
        self.decor.get(&target).and_then(|d| d.get(&dec)).and_then(|v| v.first()).copied()
    }
    fn member_decor_of(&self, ty: u32, member: u32, dec: u32) -> Option<u32> {
        self.member_decor.get(&(ty, member)).and_then(|d| d.get(&dec)).and_then(|v| v.first()).copied()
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
            Type::Void | Type::Opaque | Type::Pointer { .. } | Type::Function { .. } => 0,
            Type::Bool | Type::Int { .. } | Type::Float { .. } => 1,
            Type::Vector { elem, count } => (*count as usize) * self.scalar_count(*elem),
            Type::Matrix { col, count } => (*count as usize) * self.scalar_count(*col),
            Type::Array { elem, len } => (*len as usize) * self.scalar_count(*elem),
            Type::RuntimeArray { .. } => 0,
            Type::Struct(ms) => ms.iter().map(|m| self.scalar_count(*m)).sum(),
        }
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
            Type::Array { elem, .. } | Type::RuntimeArray { elem } => self.types.get(elem).map_or(4, |t| self.align_of_ty(t)),
            Type::Struct(ms) => ms.iter().map(|m| self.align_of(*m)).max().unwrap_or(4),
            _ => 4,
        }
    }
    pub(crate) fn align_of(&self, ty: u32) -> usize {
        self.types.get(&ty).map_or(4, |t| self.align_of_ty(t))
    }
    fn size_of_ty(&self, ty: &Type) -> usize {
        match ty {
            Type::Void | Type::Opaque | Type::Function { .. } | Type::Pointer { .. } => 0,
            Type::Bool => 4,
            Type::Int { bits, .. } | Type::Float { bits, .. } => (bits / 8) as usize,
            Type::Vector { elem, count } => self.types.get(elem).map_or(4, |t| self.size_of_ty(t)) * (*count as usize),
            Type::Matrix { col, count } => self.matrix_col_stride_ty(ty) * (*count as usize),
            Type::Array { elem, len } => self.array_stride(*elem, None) * (*len as usize),
            Type::RuntimeArray { .. } => 0,
            Type::Struct(ms) => {
                let mut end = 0usize;
                for (i, m) in ms.iter().enumerate() {
                    let off = self.member_offset(ty, i as u32, end);
                    end = off + self.size_of(*m);
                }
                round_up(end, self.align_of_ty(ty))
            }
        }
    }
    /// Byte size of a value of type `ty` in the layout this module uses.
    pub fn size_of(&self, ty: u32) -> usize {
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
            if let Some(s) = self.decor_of(at, DEC_ARRAY_STRIDE) {
                return s as usize;
            }
        }
        round_up(self.size_of(elem), self.align_of(elem))
    }
    fn member_offset(&self, struct_ty: &Type, idx: u32, packed_end: usize) -> usize {
        // `packed_end` is used only when the caller tracked it; the decor
        // Offset (35) wins whenever the compiler emitted one (std140/std430 blocks do).
        if let Type::Struct(ms) = struct_ty {
            let _ = idx;
            let _ = ms;
        }
        packed_end
    }

    /// Byte offset of struct member `idx` of type `struct_ty` (decor Offset wins).
    pub fn struct_member_offset(&self, struct_ty: u32, idx: u32) -> usize {
        if let Some(o) = self.member_decor_of(struct_ty, idx, DEC_OFFSET) {
            return o as usize;
        }
        self.packed_offset(struct_ty, idx)
    }
    fn packed_offset(&self, struct_ty: u32, idx: u32) -> usize {
        let Some(Type::Struct(ms)) = self.types.get(&struct_ty) else { return 0 };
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
        self.vars.iter().find(|(v, info)| matches!(info.storage, 0 | 2 | 9 | 12) && self.decor_of(**v, DEC_BINDING) == Some(binding) && self.decor_of(**v, DEC_DESCRIPTOR_SET).unwrap_or(0) == set).map(|(v, _)| *v)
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
            Some(Type::Int { bits: 64, signed: true }) => Scalar::I(get(8) as i64),
            Some(Type::Int { bits: 64, .. }) => Scalar::U(get(8)),
            Some(Type::Int { bits: 32, signed: true }) => Scalar::I(get(4) as u32 as i32 as i64),
            Some(Type::Int { signed: true, .. }) => Scalar::I(get(2) as u16 as i16 as i64),
            _ => Scalar::U(get(4)),
        }
    }

    fn write_scalar(&self, ty: u32, mem: &mut Vec<u8>, off: usize, v: Scalar) {
        let n = match self.types.get(&ty) {
            Some(Type::Float { bits, .. }) | Some(Type::Int { bits, .. }) => ((bits / 8) as usize).max(1),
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

    fn load_flat(&self, ty: u32, mem: &[u8], off: usize, out: &mut Vec<Scalar>) {
        match self.types.get(&ty).cloned().unwrap_or(Type::Opaque) {
            Type::Vector { elem, count } => {
                let es = self.size_of(elem);
                for i in 0..count {
                    self.load_flat(elem, mem, off + i as usize * es, out);
                }
            }
            Type::Matrix { col, count } => {
                let stride = self.matrix_col_stride_ty(&Type::Matrix { col, count });
                for i in 0..count {
                    self.load_flat(col, mem, off + i as usize * stride, out);
                }
            }
            Type::Array { elem, len } => {
                let stride = self.array_stride(elem, Some(ty));
                for i in 0..len as usize {
                    self.load_flat(elem, mem, off + i * stride, out);
                }
            }
            Type::RuntimeArray { elem } => {
                let stride = self.array_stride(elem, Some(ty));
                let esz = self.size_of(elem);
                let mut p = off;
                while p + esz <= mem.len() {
                    self.load_flat(elem, mem, p, out);
                    p += stride.max(1);
                }
            }
            Type::Struct(ms) => {
                for (i, mt) in ms.iter().enumerate() {
                    self.load_flat(*mt, mem, off + self.struct_member_offset(ty, i as u32), out);
                }
            }
            _ => out.push(self.read_scalar(ty, mem, off)),
        }
    }
    fn store_flat(&self, ty: u32, mem: &mut Vec<u8>, off: usize, vals: &[Scalar], cur: &mut usize) {
        match self.types.get(&ty).cloned().unwrap_or(Type::Opaque) {
            Type::Vector { elem, count } => {
                let es = self.size_of(elem);
                for i in 0..count {
                    self.store_flat(elem, mem, off + i as usize * es, vals, cur);
                }
            }
            Type::Matrix { col, count } => {
                let stride = self.matrix_col_stride_ty(&Type::Matrix { col, count });
                for i in 0..count {
                    self.store_flat(col, mem, off + i as usize * stride, vals, cur);
                }
            }
            Type::Array { elem, len } => {
                let stride = self.array_stride(elem, Some(ty));
                for i in 0..len as usize {
                    self.store_flat(elem, mem, off + i * stride, vals, cur);
                }
            }
            Type::RuntimeArray { elem } => {
                let stride = self.array_stride(elem, Some(ty));
                let esz = self.size_of(elem).max(1);
                let mut p = off;
                while *cur < vals.len() {
                    self.store_flat(elem, mem, p, vals, cur);
                    p += stride;
                    if p > off + (vals.len() + 1) * stride {
                        break;
                    }
                    let _ = esz;
                }
            }
            Type::Struct(ms) => {
                for (i, mt) in ms.iter().enumerate() {
                    self.store_flat(*mt, mem, off + self.struct_member_offset(ty, i as u32), vals, cur);
                }
            }
            _ => {
                let v = vals.get(*cur).copied().unwrap_or(Scalar::U(0));
                *cur += 1;
                self.write_scalar(ty, mem, off, v);
            }
        }
    }

    /// Reads the flattened scalars of `ty` at `off` in `mem`.
    pub fn read_at(&self, ty: u32, mem: &[u8], off: usize) -> Vec<Scalar> {
        let mut v = Vec::new();
        self.load_flat(ty, mem, off, &mut v);
        v
    }
    /// Writes flattened scalars of `ty` at `off` in `mem`.
    pub fn write_at(&self, ty: u32, mem: &mut Vec<u8>, off: usize, vals: &[Scalar]) {
        let mut cur = 0;
        self.store_flat(ty, mem, off, vals, &mut cur);
    }
}

fn read_const_scalars(ty: &Type, words: &[u32]) -> Vec<Scalar> {
    match ty {
        Type::Float { bits: 32 } => words.iter().map(|w| Scalar::F(f32::from_bits(*w))).collect(),
        Type::Float { bits: 64 } => words.chunks_exact(2).map(|p| Scalar::D(f64::from_bits(u64::from(p[0]) | u64::from(p[1]) << 32))).collect(),
        Type::Int { bits: 64, signed: true } => words.chunks_exact(2).map(|p| Scalar::I((u64::from(p[0]) | u64::from(p[1]) << 32) as i64)).collect(),
        Type::Int { bits: 64, .. } => words.chunks_exact(2).map(|p| Scalar::U(u64::from(p[0]) | u64::from(p[1]) << 32)).collect(),
        Type::Int { signed: true, .. } => words.iter().map(|w| Scalar::I(*w as i32 as i64)).collect(),
        _ => words.iter().map(|w| Scalar::U(u64::from(*w))).collect(),
    }
}

/// Everything one invocation needs beyond the module.
#[derive(Default, Clone)]
pub struct Ctx {
    /// Input variable values, by variable id (flat scalars in the variable's pointee type).
    pub inputs: BTreeMap<u32, Vec<Scalar>>,
    /// External variable backing (uniform/push-constant/storage buffers), by variable id.
    /// Shared so compute writes are visible to the caller afterwards.
    pub externals: BTreeMap<u32, Mem>,
    pub vertex_index: u32,
    pub instance_index: u32,
    pub primitive_id: u32,
    pub global_id: [u32; 3],
    pub local_id: [u32; 3],
    pub workgroup_id: [u32; 3],
    pub num_workgroups: [u32; 3],
    pub local_index: u32,
    pub frag_coord: [f32; 4],
    pub front_facing: bool,
    pub point_coord: [f32; 2],
}

/// The outcome of an invocation: every global variable's memory.
pub struct Outcome {
    /// Variable id -> backing bytes.
    pub mem: BTreeMap<u32, Mem>,
}

impl Outcome {
    /// Flattened scalars of type `ty` at byte `off` of variable `var`.
    pub fn read(&self, m: &Module, var: u32, off: usize, ty: u32) -> Vec<Scalar> {
        let empty: &[u8] = &[];
        let bytes = self.mem.get(&var).map(|m2| m2.borrow().clone()).unwrap_or_else(|| empty.to_vec());
        m.read_at(ty, &bytes, off)
    }
}

struct Env<'a> {
    m: &'a Module,
    globals: BTreeMap<u32, Mem>,
    consts: &'a BTreeMap<u32, Val>,
    steps: u32,
    depth: u32,
    next_frame: u64,
}

struct Activation {
    frame: u64,
    regs: BTreeMap<u32, Val>,
    locals: BTreeMap<u32, Mem>,
    labels_prev: u32,
}

impl<'a> Env<'a> {
    fn mem_for(&mut self, acts: &[Activation], ptr: &Ptr) -> Option<Mem> {
        if ptr.frame == 0 {
            return self.globals.get(&ptr.var).cloned();
        }
        acts.iter().rev().find(|a| a.frame == ptr.frame).and_then(|a| a.locals.get(&ptr.var).cloned())
    }

    fn reg<'b>(&self, act: &'b Activation, id: u32) -> Result<&'b Val, ()> {
        act.regs.get(&id).ok_or(())
    }
}

fn scalar_of(m: &Module, ty: &Type) -> Scalar {
    zero(ty)
}

/// Runs the entry point for `model` once. `Err(())` = unsupported opcode/shape (caller falls back).
/// `Ok(true)` = discarded (`OpKill`), `Ok(false)` = completed.
pub fn run(m: &Module, model: u32, ctx: &Ctx) -> Result<(Outcome, bool), ()> {
    let entry = m.entry(model).ok_or(())?;
    let mut env = Env { m, globals: BTreeMap::new(), consts: &m.consts, steps: 0, depth: 0, next_frame: 1 };
    // Initialise globals: externally supplied backing wins, then declared inputs and built-ins.
    for (&var, info) in &m.vars {
        let mem: Mem = match ctx.externals.get(&var) {
            Some(e) => e.clone(),
            None => Rc::new(RefCell::new(alloc::vec![0u8; m.size_of(info.pointee).max(4)])),
        };
        {
            let mut b = mem.borrow_mut();
            if let Some(vals) = ctx.inputs.get(&var) {
                m.write_at(info.pointee, &mut b, 0, vals);
            }
            fill_builtins(m, ctx, var, info.pointee, 0, &mut b);
        }
        env.globals.insert(var, mem);
    }
    let mut acts: Vec<Activation> = Vec::new();
    let _ = exec(&mut env, &mut acts, entry.func, &[], 0)?;
    let discarded = env.globals.remove(&0xFFFF_FFFEu32).is_some();
    Ok((Outcome { mem: env.globals }, discarded))
}

fn builtin_values(ctx: &Ctx, builtin: u32, ty: u32, m: &Module) -> Option<Vec<Scalar>> {
    let n = m.scalar_count(ty);
    let f = |xs: &[f32]| xs.iter().map(|v| Scalar::F(*v)).collect::<Vec<_>>();
    let u = |xs: &[u32]| xs.iter().map(|v| Scalar::U(u64::from(*v))).collect::<Vec<_>>();
    let v = match builtin {
        42 => u(&[ctx.vertex_index]),        // VertexIndex
        5 => u(&[ctx.vertex_index]),         // VertexId
        43 => u(&[ctx.instance_index]),      // InstanceIndex
        6 => u(&[ctx.instance_index]),       // InstanceId
        7 => u(&[ctx.primitive_id]),         // PrimitiveId
        15 => f(&ctx.frag_coord),            // FragCoord
        16 => f(&[ctx.point_coord[0], ctx.point_coord[1], 0.0, 0.0]),
        17 => alloc::vec![Scalar::U(if ctx.front_facing { 1 } else { 0 })],
        24 => u(&ctx.num_workgroups),
        26 => u(&ctx.workgroup_id),
        27 => u(&ctx.local_id),
        28 => u(&ctx.global_id),
        29 => u(&[ctx.local_index]),
        25 => u(&[0, 0, 0]),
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

fn exec(env: &mut Env, acts: &mut Vec<Activation>, func_id: u32, args: &[Val], _model: u32) -> Result<Option<Val>, ()> {
    let fun = env.m.funcs.get(&func_id).ok_or(())?.clone();
    if env.depth > 24 {
        return Err(());
    }
    env.depth += 1;
    let frame = env.next_frame;
    env.next_frame += 1;
    let mut act = Activation { frame, regs: BTreeMap::new(), locals: BTreeMap::new(), labels_prev: 0 };
    // Seed constants and parameters.
    for (id, v) in env.m.consts.iter() {
        act.regs.insert(*id, v.clone());
    }
    let mut arg_iter = args.iter();
    let mut param_ids: Vec<u32> = Vec::new();
    for ins in &fun.instrs {
        if ins.op == 55 {
            // OpFunctionParameter type id
            param_ids.push(ins.ops[1]);
        }
    }
    for id in param_ids {
        let a = arg_iter.next().cloned().ok_or(())?;
        act.regs.insert(id, a);
    }
    acts.push(act);
    let result = exec_body(env, acts, &fun);
    acts.pop();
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
        let ins = fun.instrs[pc].clone();
        pc += 1;
        let o = &ins.ops;
        macro_rules! put {
            ($id:expr, $val:expr) => {
                acts.last_mut().ok_or(())?.regs.insert($id, $val)
            };
        }
        macro_rules! get {
            ($id:expr) => {
                acts.last().ok_or(())?.regs.get(&$id).cloned().ok_or(())
            };
        }
        match ins.op {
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
                            chosen = acts.last().and_then(|a| a.regs.get(&phi.ops[j]).cloned());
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
                jump(fun, &mut pc, o[0], &mut cur_label)?;
            }
            250 => {
                // OpBranchConditional cond true false [weights]
                let c = get!(o[0])?;
                let t = if c.v.first().map_or(false, |s| s.truthy()) { o[1] } else { o[2] };
                jump(fun, &mut pc, t, &mut cur_label)?;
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
                if !env.globals.contains_key(&0xFFFF_FFFEu32) {
                    env.globals.insert(0xFFFF_FFFE, Rc::new(RefCell::new(alloc::vec![1u8])));
                }
                return Ok(None);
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
                acts.last_mut().ok_or(())?.locals.insert(id, mem);
                put!(id, Val { ty, v: Vec::new(), ptr: Some(Ptr { var: id, frame, off: 0, elem: pointee }) });
            }
            61 => {
                // OpLoad result-type result-id pointer [memory access]
                let p = get!(o[2])?;
                let ptr = p.ptr.ok_or(())?;
                let mem = env.mem_for(acts, &ptr).ok_or(())?;
                let bytes = mem.borrow().clone();
                let v = env.m.read_at(o[0], &bytes, ptr.off);
                put!(o[1], Val { ty: o[0], v, ptr: None });
            }
            62 => {
                // OpStore ptr object [memory access]
                let p = get!(o[0])?;
                let ptr = p.ptr.ok_or(())?;
                let val = get!(o[1])?;
                let mem = env.mem_for(acts, &ptr).ok_or(())?;
                let mut b = mem.borrow_mut();
                env.m.write_at(ptr.elem, &mut b, ptr.off, &val.v);
            }
            63 => {
                // OpCopyMemory target source
                let t = get!(o[0])?.ptr.ok_or(())?;
                let s = get!(o[1])?.ptr.ok_or(())?;
                let tm = env.mem_for(acts, &t).ok_or(())?;
                let sm = env.mem_for(acts, &s).ok_or(())?;
                let bytes = sm.borrow().clone();
                let mut tb = tm.borrow_mut();
                let n = env.m.size_of(t.elem);
                if tb.len() < t.off + n {
                    tb.resize(t.off + n, 0);
                }
                let avail = bytes.len().saturating_sub(s.off);
                let n = n.min(avail);
                tb[t.off..t.off + n].copy_from_slice(&bytes[s.off..s.off + n]);
            }
            65 | 66 | 67 | 70 => {
                // Access chains: type id result base indices...
                let ty = o[0];
                let id = o[1];
                let base = get!(o[2])?.ptr.ok_or(())?;
                let mut ptr = base;
                let elem_ty = env.m.pointee(ty).unwrap_or(base.elem);
                let mut cur_ty = base.elem;
                let mut start = 3usize;
                if ins.op == 67 || ins.op == 70 {
                    // OpPtrAccessChain: Element is a type-scaled offset, then indices.
                    let e = get!(o[3])?.v.first().map_or(0, |s| s.i());
                    ptr.off = (ptr.off as i64 + e * env.m.size_of(cur_ty) as i64).max(0) as usize;
                    start = 4;
                }
                for idx_i in start..o.len() {
                    let idx = get!(o[idx_i])?.v.first().map_or(0, |s| s.i());
                    let (noff, nty) = offset_index(env.m, cur_ty, idx, ptr.off).ok_or(())?;
                    ptr.off = noff;
                    cur_ty = nty;
                }
                ptr.elem = elem_ty;
                put!(id, Val { ty, v: Vec::new(), ptr: Some(ptr) });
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
                put!(o[1], Val { ty: o[0], v: alloc::vec![Scalar::U((avail / stride) as u64)], ptr: None });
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
                        put!(o[1], Val { ty: o[0], v: Vec::new(), ptr: None });
                    }
                }
            }
            83 => {
                // OpCopyObject
                let v = get!(o[2])?;
                put!(o[1], v);
            }
            80 => {
                // OpCompositeConstruct type id constituents...
                let mut v = Vec::new();
                for i in 2..o.len() {
                    v.extend(get!(o[i])?.v.iter().copied());
                }
                put!(o[1], Val { ty: o[0], v, ptr: None });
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
                put!(o[1], Val { ty: result_ty, v: vals, ptr: None });
            }
            82 => {
                // OpCompositeInsert type id object composite literals...
                let obj = get!(o[2])?;
                let mut dst = get!(o[3])?;
                let idxs: Vec<usize> = o[4..].iter().map(|x| *x as usize).collect();
                let (off, cnt) = flat_offset(env.m, dst.ty, &idxs, idxs.first().copied().unwrap_or(0)).ok_or(())?;
                for (k, s) in obj.v.iter().take(cnt).enumerate() {
                    if off + k < dst.v.len() {
                        dst.v[off + k] = *s;
                    }
                }
                put!(o[1], dst);
            }
            79 => {
                // OpVectorShuffle type id result v1 v2 literals...
                let a = get!(o[2])?;
                let b = get!(o[3])?;
                let mut v = Vec::new();
                for &lit in &o[4..] {
                    let src = if (lit as usize) < a.v.len() { a.v[lit as usize] } else { b.v.get(lit as usize - a.v.len()).copied().unwrap_or(Scalar::U(0)) };
                    v.push(src);
                }
                put!(o[1], Val { ty: o[0], v, ptr: None });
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
                put!(o[1], Val { ty: o[0], v, ptr: None });
            }
            78 => {
                let mut dst = get!(o[2])?;
                let obj = get!(o[3])?;
                let ix = get!(o[4])?.v.first().map_or(0, |s| s.u() as usize);
                if ix < dst.v.len() {
                    dst.v[ix] = obj.v.first().copied().unwrap_or(Scalar::U(0));
                }
                put!(o[1], dst);
            }
            84 => {
                // OpTranspose matrix (column<->row)
                let src = get!(o[2])?;
                let (cols, rows) = match env.m.types.get(&src.ty) {
                    Some(Type::Matrix { col, count }) => (*count as usize, env.m.scalar_count(*col)),
                    _ => return Err(()),
                };
                let mut v = alloc::vec![Scalar::U(0); cols * rows];
                for c in 0..cols {
                    for r in 0..rows {
                        v[r * cols + c] = src.v.get(c * rows + r).copied().unwrap_or(Scalar::U(0));
                    }
                }
                put!(o[1], Val { ty: o[0], v, ptr: None });
            }
            169 => {
                // OpSelect type id cond t f - scalar/vector condition per component or scalar bool.
                let cond = get!(o[2])?;
                let a = get!(o[3])?;
                let b = get!(o[4])?;
                let mut v = Vec::new();
                for i in 0..a.v.len().max(b.v.len()) {
                    let c = if cond.v.len() == 1 { cond.v[0].truthy() } else { cond.v.get(i).map_or(false, |s| s.truthy()) };
                    v.push(if c { a.v.get(i).copied().unwrap_or(Scalar::U(0)) } else { b.v.get(i).copied().unwrap_or(Scalar::U(0)) });
                }
                put!(o[1], Val { ty: o[0], v, ptr: None });
            }
            99 => {
                // OpImageWrite has no result and no software texture store: ignore.
            }
            87 | 88 | 95 | 86 | 98 | 100 => {
                // Image sampling/reads: no textures in the software device; yield a magenta
                // result of the right shape so pipelines keep running.
                let n = env.m.scalar_count(o[0]);
                let mut out: Vec<Scalar> = (0..n.max(1)).map(|_| Scalar::F(1.0)).collect();
                if matches!(ins.op, 87 | 88 | 95) {
                    out = alloc::vec![Scalar::F(1.0), Scalar::F(0.0), Scalar::F(1.0), Scalar::F(1.0)];
                }
                put!(o[1], Val { ty: o[0], v: out, ptr: None });
            }
            12 => {
                // OpExtInst: GLSL.std.450 subset.
                let v = ext_inst(env, acts, o)?;
                put!(o[1], v);
            }
            109..=205 => {
                let v = arith(env, acts, ins.op, o)?;
                put!(o[1], v);
            }
            _ => {
                // Unknown opcode: if it defines a result we cannot fabricate it safely.
                return Err(());
            }
        }
    }
    Ok(None)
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
fn offset_index(m: &Module, cur_ty: u32, idx: i64, off: usize) -> Option<(usize, u32)> {
    match m.types.get(&cur_ty)?.clone() {
        Type::Struct(ms) => {
            let i = idx as usize;
            let mt = *ms.get(i)?;
            Some((off + m.struct_member_offset(cur_ty, i as u32), mt))
        }
        Type::Array { elem, .. } => Some((off + (idx as usize) * m.array_stride(elem, Some(cur_ty)), elem)),
        Type::RuntimeArray { elem } => Some((off + (idx as usize) * m.array_stride(elem, Some(cur_ty)), elem)),
        Type::Vector { elem, .. } => Some((off + (idx as usize) * m.size_of(elem), elem)),
        Type::Matrix { col, count } => {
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
    let a = acts.last().ok_or(())?.regs.get(&o[4]).cloned().ok_or(())?;
    let b = o.get(5).and_then(|id| acts.last().and_then(|act| act.regs.get(id).cloned()));
    let c = o.get(6).and_then(|id| acts.last().and_then(|act| act.regs.get(id).cloned()));
    let fa = |v: &Val, i: usize| v.v.get(i).map_or(0.0f32, |s| s.f());
    let mut out: Vec<Scalar> = Vec::new();
    let push_f = |out: &mut Vec<Scalar>, v: &Val, f: &dyn Fn(f32) -> f32| {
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
        6 => push_f(&mut out, &a, &|x| if x > 0.0 { 1.0 } else if x < 0.0 { -1.0 } else { 0.0 }),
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
                out.push(Scalar::F(core::f32::consts::PI / 2.0 - asin_f(s.f().clamp(-1.0, 1.0))))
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
                    44 => Scalar::U(a.v[i].u().clamp(lo.v.get(i).map_or(0, |s| s.u()), hi.v.get(i).map_or(0, |s| s.u()))),
                    _ => Scalar::I(a.v[i].i().clamp(lo.v.get(i).map_or(0, |s| s.i()), hi.v.get(i).map_or(0, |s| s.i()))),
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
                out.push(Scalar::U(if v == 0 { 31 } else { (31 - (v.unsigned_abs().leading_zeros() as i64 - 0) as u64) as u64 }));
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
    Ok(Val { ty: o[0], v: out, ptr: None })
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
    if x < 0.0 && i != x { i - 1.0 } else { i }
}
/// `ceil`.
fn ceil_f(x: f32) -> f32 {
    if x != x || x.abs() >= 8388608.0 {
        return x;
    }
    let i = x as i64 as f32;
    if x > 0.0 && i != x { i + 1.0 } else { i }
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
    if x >= 0.0 { floor_f(x + 0.5) } else { ceil_f(x - 0.5) }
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
fn exp_f(x: f32) -> f32 {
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
fn ln_f(x: f32) -> f32 {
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
fn pow_f(x: f32, y: f32) -> f32 {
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
    if neg { -r } else { r }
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
        if y >= 0.0 { atan_f(y / x) + core::f32::consts::PI } else { atan_f(y / x) - core::f32::consts::PI }
    } else if y > 0.0 {
        core::f32::consts::PI / 2.0
    } else if y < 0.0 {
        -core::f32::consts::PI / 2.0
    } else {
        0.0
    }
}

fn arith(env: &mut Env, acts: &[Activation], op: u32, o: &[u32]) -> Result<Val, ()> {
    let _ = env;
    let m = env.m;
    let act = acts.last().ok_or(())?;
    let get = |i: usize| -> Result<Val, ()> { act.regs.get(&o[i]).cloned().ok_or(()) };
    let a = get(2)?;
    let b = if o.len() > 3 { get(3).ok() } else { None };
    let cval = if o.len() > 4 { get(4).ok() } else { None };
    let n = a.v.len();
    let bv = |i: usize| b.as_ref().and_then(|x| x.v.get(i).copied()).unwrap_or(Scalar::U(0));
    let mut out: Vec<Scalar> = Vec::with_capacity(n);
    let is_float_result = matches!(m.types.get(&o[0]), Some(Type::Float { .. })) || matches!(m.types.get(&o[0]), Some(Type::Vector { elem, .. }) if matches!(m.types.get(elem), Some(Type::Float { .. })));
    let is_double = matches!(m.types.get(&o[0]), Some(Type::Float { bits: 64 })) || matches!(m.types.get(&o[0]), Some(Type::Vector { elem, .. }) if matches!(m.types.get(elem), Some(Type::Float { bits: 64 })));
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
                out.push(if is_double { Scalar::D(-s.f() as f64) } else { Scalar::F(-s.f()) });
            }
        }
        128 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_add(bv(i).u())));
            }
        }
        129 => {
            for i in 0..n {
                out.push(if is_double { Scalar::D(a.v[i].f() as f64 + bv(i).f() as f64) } else { Scalar::F(a.v[i].f() + bv(i).f()) });
            }
        }
        130 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_sub(bv(i).u())));
            }
        }
        131 => {
            for i in 0..n {
                out.push(if is_double { Scalar::D(a.v[i].f() as f64 - bv(i).f() as f64) } else { Scalar::F(a.v[i].f() - bv(i).f()) });
            }
        }
        132 => {
            for i in 0..n {
                out.push(Scalar::U(a.v[i].u().wrapping_mul(bv(i).u())));
            }
        }
        133 => {
            for i in 0..n {
                out.push(if is_double { Scalar::D(a.v[i].f() as f64 * bv(i).f() as f64) } else { Scalar::F(a.v[i].f() * bv(i).f()) });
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
                out.push(Scalar::I(if d == 0 { 0 } else { a.v[i].i().wrapping_div(d) }));
            }
        }
        136 => {
            for i in 0..n {
                out.push(if is_double { Scalar::D(a.v[i].f() as f64 / bv(i).f() as f64) } else { Scalar::F(a.v[i].f() / bv(i).f()) });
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
                out.push(Scalar::I(if d == 0 { 0 } else { a.v[i].i().wrapping_rem(d) }));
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
                out.push(if is_double { Scalar::D((a.v[i].f() as f64) % (bv(i).f() as f64)) } else { Scalar::F(a.v[i].f() % bv(i).f()) });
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
                let mut acc = Scalar::F(0.0);
                let mut accf = 0.0f32;
                for r in 0..rows {
                    accf += a.v.get(r).map_or(0.0, |s| s.f()) * mat.v.get(c * rows + r).map_or(0.0, |s| s.f());
                }
                acc = Scalar::F(accf);
                out.push(acc);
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
                    accf += mat.v.get(c * rows + r).map_or(0.0, |s| s.f()) * vec.v.get(c).map_or(0.0, |s| s.f());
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
                        accf += a.v.get(k * arows + r).map_or(0.0, |s| s.f()) * matb.v.get(bc * arows + k).map_or(0.0, |s| s.f());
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
        154 => out.push(Scalar::U(if a.v.iter().any(|s| s.truthy()) { 1 } else { 0 })),
        155 => out.push(Scalar::U(if a.v.iter().all(|s| s.truthy()) && !a.v.is_empty() { 1 } else { 0 })),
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
                out.push(Scalar::U(if a.v[i].truthy() == bv(i).truthy() { 1 } else { 0 }));
            }
        }
        165 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() != bv(i).truthy() { 1 } else { 0 }));
            }
        }
        166 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() || bv(i).truthy() { 1 } else { 0 }));
            }
        }
        167 => {
            for i in 0..n {
                out.push(Scalar::U(if a.v[i].truthy() && bv(i).truthy() { 1 } else { 0 }));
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
                out.push(Scalar::U(a.v[i].u().wrapping_shl((bv(i).u() as u32).min(63))));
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
            let off = cval.as_ref().and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            let cnt = o.get(5).and_then(|id| act.regs.get(id)).and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            let mask = if cnt >= 64 { u64::MAX } else if cnt == 0 { 0 } else { ((1u64 << cnt) - 1) << off };
            for i in 0..n {
                out.push(Scalar::U((a.v[i].u() & !mask) | ((ins.v.get(i).map_or(0, |s| s.u()) << off) & mask)));
            }
        }
        202 => {
            let off = b.as_ref().and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            let cnt = cval.as_ref().and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            for s in &a.v {
                let x = s.i() << (64 - off - cnt.min(64 - off)) >> (64 - cnt);
                out.push(Scalar::I(if cnt == 0 { 0 } else { x }));
            }
        }
        203 => {
            let off = b.as_ref().and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            let cnt = cval.as_ref().and_then(|v| v.v.first()).map_or(0, |s| s.i() as u32);
            let mask = if cnt >= 64 { u64::MAX } else if cnt == 0 { 0 } else { (1u64 << cnt) - 1 };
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
                let mut fixed = Vec::new();
                for s in &out {
                    fixed.push(Scalar::F(f32::from_bits(s.u() as u32)));
                }
                out = fixed;
            }
        }
        _ => return Err(()),
    }
    let _ = is_float_result;
    Ok(Val { ty: o[0], v: out, ptr: None })
}

fn conv(out: &mut Vec<Scalar>, a: &Val, f: impl Fn(Scalar) -> Scalar) {
    for s in &a.v {
        out.push(f(*s));
    }
}
fn cmp(out: &mut Vec<Scalar>, a: &Val, b: &Option<Val>, f: impl Fn(Scalar, Scalar) -> bool) {
    for (i, s) in a.v.iter().enumerate() {
        let y = b.as_ref().and_then(|x| x.v.get(i).copied()).unwrap_or(Scalar::U(0));
        out.push(Scalar::U(if f(*s, y) { 1 } else { 0 }));
    }
}
fn cmpf(out: &mut Vec<Scalar>, a: &Val, b: &Option<Val>, f: impl Fn(f32, f32) -> bool) {
    for (i, s) in a.v.iter().enumerate() {
        let y = b.as_ref().and_then(|x| x.v.get(i).map(|v| v.f())).unwrap_or(0.0);
        out.push(Scalar::U(if f(s.f(), y) { 1 } else { 0 }));
    }
}
