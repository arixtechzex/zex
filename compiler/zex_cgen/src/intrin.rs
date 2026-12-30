//! Runtime operations as C.

use zex_zir::ir::*;

use crate::func::{c_string, Fc};
use crate::types::int_s;

impl<'g, 'a> Fc<'g, 'a> {
    pub fn intrinsic(&mut self, name: &str, tys: &[TyId], args: &[Operand], dest: &Place) {
        match self.intrinsic_expr(name, tys, args, dest) {
            Some(e) if e.is_empty() => {}
            Some(e) => {
                let dt = self.place_ty(dest);
                if self.is_void(dt) {
                    self.line(format!("{e};"));
                } else {
                    self.set(dest, &e);
                }
            }
            None => self
                .g
                .err(format!("unsupported: the runtime operation `{name}`")),
        }
    }

    /// Whether the value is a `*c_char`.
    fn is_c_str(&mut self, o: &Operand) -> bool {
        let t = self.op_ty(o);
        match self.zty(t) {
            Ty::Raw(a) => matches!(self.zty(*a), Ty::Int(IntK::I8)),
            _ => false,
        }
    }

    /// The operation as an expression; empty if it was emitted as
    /// statements that fill `dest`.
    fn intrinsic_expr(
        &mut self,
        name: &str,
        tys: &[TyId],
        args: &[Operand],
        dest: &Place,
    ) -> Option<String> {
        let (group, op) = name.split_once('.')?;
        let xs: Vec<String> = args
            .iter()
            .map(|o| match (group, o) {
                // The location to show for a panic, as text for the runtime.
                ("mem" | "ptr" | "atomic", _) => self.op(o),
                (_, Operand::Const(Const::CStr(s), _)) => c_string(s.as_bytes()),
                _ if self.is_c_str(o) => format!("(const char *){}", self.op(o)),
                _ => self.op(o),
            })
            .collect();
        let x = xs.first().cloned().unwrap_or_default();
        let y = xs.get(1).cloned().unwrap_or_default();
        let all = xs.join(", ");
        let t0 = tys.first().copied();
        let dt = self.place_ty(dest);
        Some(match group {
            "test" => match op {
                "failed" => format!("zx_test_failed({x})"),
                "catch" => format!("zx_catch({x})"),
                _ => return None,
            },
            "io" => match op {
                "print" => format!("zx_print({x})"),
                "eprint" => format!("zx_eprint({x})"),
                _ => return None,
            },
            "mem" | "ptr" => {
                let ct = self.ty(t0?);
                match op {
                    "within" => format!("{x} + {y}"),
                    // Defined for every number, unlike pointer addition in C.
                    "offset" => {
                        format!("({ct} *)((uintptr_t){x} + (uintptr_t){y} * sizeof({ct}))")
                    }
                    "read_volatile" => format!("*(volatile {ct} *){x}"),
                    "write_volatile" => format!("*(volatile {ct} *){x} = {y}"),
                    // A single value goes through registers. The two places may overlap, and gcc
                    // would call `memmove` for that.
                    "copy" if matches!(args.get(2), Some(Operand::Const(Const::Int(1, _), _))) => {
                        format!("zx_copy_one({x}, {y}, sizeof({ct}))")
                    }
                    "copy" => format!("zx_mem_copy({all}, sizeof({ct}))"),
                    "set" => format!("zx_mem_set({all}, sizeof({ct}))"),
                    "transmute" => {
                        let d = self.place(dest);
                        let tmp = self.tmp();
                        self.line(format!("{ct} {tmp} = {x};"));
                        self.line(format!("memcpy(&{d}, &{tmp}, sizeof({tmp}));"));
                        String::new()
                    }
                    "zeroed" => {
                        let d = self.place(dest);
                        self.line(format!("memset(&{d}, 0, sizeof({ct}));"));
                        String::new()
                    }
                    _ => return None,
                }
            }
            "time" => match op {
                "now_ms" => "zx_now_ms()".into(),
                "sleep" => format!("zx_sleep({x})"),
                _ => return None,
            },
            // These can leave the frame, which a plain C call never does.
            "task" => match op {
                "limited" => format!("zx_wait_timeout({all})"),
                "blocking" => format!("zx_wait_blocking({all})"),
                "point" => "zx_wait_point()".into(),
                "hold" => "zx_ctx_hold()".into(),
                "free" => format!("zx_ctx_free({x})"),
                "resume" => "zx_wait_resume()".into(),
                "group_panic" => "zx_job_group_panic()".into(),
                _ => return None,
            },
            "value" if op == "move" => match self.zty(t0?) {
                Ty::Dyn(_) => format!("zx_dyn_move({all})"),
                _ => format!("zx_fn_move({all})"),
            },
            "atomic" => {
                const SEQ: &str = "__ATOMIC_SEQ_CST";
                match op {
                    "load" => format!("__atomic_load_n({x}, {SEQ})"),
                    "load_acquire" => format!("__atomic_load_n({x}, __ATOMIC_ACQUIRE)"),
                    "load_relaxed" => format!("__atomic_load_n({x}, __ATOMIC_RELAXED)"),
                    "store" => format!("__atomic_store_n({x}, {y}, {SEQ})"),
                    "store_release" => format!("__atomic_store_n({x}, {y}, __ATOMIC_RELEASE)"),
                    "store_relaxed" => format!("__atomic_store_n({x}, {y}, __ATOMIC_RELAXED)"),
                    "swap" => format!("__atomic_exchange_n({x}, {y}, {SEQ})"),
                    // These wrap around on signed integers too (C11 §7.17.7.5).
                    "add" => format!("__atomic_fetch_add({x}, {y}, {SEQ})"),
                    "sub" => format!("__atomic_fetch_sub({x}, {y}, {SEQ})"),
                    "compare_swap" => {
                        let ct = self.ty(t0?);
                        let was = self.tmp();
                        let new = xs.get(2)?;
                        self.line(format!("{ct} {was} = {y};"));
                        format!(
                            "__atomic_compare_exchange_n({x}, &{was}, {new}, false, {SEQ}, {SEQ})"
                        )
                    }
                    _ => return None,
                }
            }
            "count" => format!("zx_count_{op}({all})"),
            "cell" => match op {
                "new" => {
                    let ct = self.ty(dt);
                    format!("({ct}){{.zm_val = {x}}}")
                }
                "check_read" | "begin_read" | "check_edit" | "begin_edit" => {
                    format!("zx_cell_{op}(&{x}->zm_lent, {y})")
                }
                "end_read" => format!("{x}->zm_lent -= 1"),
                "end_edit" => format!("{x}->zm_lent = 0"),
                _ => return None,
            },
            "panic" if op == "at" => format!("zx_panic({all})"),
            "panic" => format!("zx_panic_{op}({all})"),
            "str" => match op {
                "ptr" => format!("(uint8_t *){x}.ptr"),
                "block" => format!("(uint8_t *){x}.block"),
                "eq" => format!("zx_str_eq({all})"),
                "len" => format!("zx_len({x}.len)"),
                _ => return None,
            },
            "bytes" => match op {
                "ptr" => format!("(uint8_t *){x}.ptr"),
                "len" => format!("zx_len({x}.len)"),
                _ => return None,
            },
            "hash" => match op {
                "mix" => format!("zx_hash_mix({all})"),
                "key" => format!("zx_hash_key[{x}]"),
                "bits" => format!("(uint64_t){x}"),
                _ => return None,
            },
            "bits" => match op {
                "rotate" => {
                    let Ty::Int(k) = self.zty(t0?) else {
                        return None;
                    };
                    let (w, m) = (k.bits(), k.bits() - 1);
                    let x = format!("(uint{}_t){x}", w.max(32));
                    format!("(uint{w}_t)({x} << ({y} & {m}) | {x} >> (({w} - ({y} & {m})) & {m}))")
                }
                "ones" => format!("__builtin_popcountll({x})"),
                "leading" => format!("{x} ? __builtin_clzll({x}) : 64"),
                "trailing" => format!("{x} ? __builtin_ctzll({x}) : 64"),
                _ => return None,
            },
            "int" => {
                let Ty::Int(k) = self.zty(t0?) else {
                    return None;
                };
                let s = int_s(*k);
                match op {
                    "abs" | "min" | "max" | "pow" => format!("zx_{op}_{s}({all})"),
                    "saturating_add" => format!("zx_satadd_{s}({all})"),
                    "saturating_sub" => format!("zx_satsub_{s}({all})"),
                    "saturating_mul" => format!("zx_satmul_{s}({all})"),
                    "to_char" => {
                        let some = self.opt(dt, Some(&format!("(uint32_t){x}")));
                        let none = self.opt(dt, None);
                        format!("zx_is_char(zx_wide_{s}({x})) ? {some} : {none}")
                    }
                    _ => return None,
                }
            }
            "float" => {
                let f = if matches!(self.zty(t0?), Ty::F32) {
                    "f"
                } else {
                    ""
                };
                match op {
                    "to_int" => format!("zx_f64_to_int({all})"),
                    "to_f32" => format!("(float){x}"),
                    "to_f64" => format!("(double){x}"),
                    "abs" => format!("fabs{f}({x})"),
                    "sqrt" | "floor" | "ceil" | "round" => format!("{op}{f}({x})"),
                    "min" | "max" => format!("f{op}{f}({all})"),
                    "is_nan" => format!("isnan({x})"),
                    _ => return None,
                }
            }
            "math" => match op {
                "sqrt" | "sin" | "cos" | "tan" | "log10" | "exp" | "pow" => {
                    format!("{op}({all})")
                }
                "ln" => format!("log({x})"),
                _ => return None,
            },
            "duration" => match op {
                "to_ns" => x,
                "to_us" => format!("{x} / 1000"),
                "to_ms" => format!("{x} / 1000000"),
                "to_s" => format!("{x} / 1000000000"),
                _ => return None,
            },
            "size" => match op {
                "to_bytes" => x,
                "to_kb" => format!("{x} / 1024"),
                "to_mb" => format!("{x} / 1048576"),
                _ => return None,
            },
            "char" => match op {
                "to_int" => format!("(int64_t){x}"),
                _ => return None,
            },
            "range" => {
                let Ty::Range(a) = *self.zty(t0?) else {
                    return None;
                };
                match op {
                    "is_empty" => {
                        format!("({x}.zm_incl ? {x}.zm_lo > {x}.zm_hi : {x}.zm_lo >= {x}.zm_hi)")
                    }
                    "contains" => {
                        format!("({y} >= {x}.zm_lo && ({x}.zm_incl ? {y} <= {x}.zm_hi : {y} < {x}.zm_hi))")
                    }
                    "len" => {
                        let Ty::Int(k) = self.zty(a) else {
                            return None;
                        };
                        let w = format!("zx_wide_{}", int_s(*k));
                        format!("zx_range_len({w}({x}.zm_lo), {w}({x}.zm_hi), {x}.zm_incl, {y})")
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
}
