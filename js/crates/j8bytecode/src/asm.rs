//! The textual assembly: `Asm::print` and `Asm::parse` round-trip (Discussion #153, topic 8b).
//!
//! ```text
//! L0:
//!   add        r4, r2, r3   ; comments run to the end of the line
//!   jlt.ri     r2, 10, L0
//!   call.named #3, 1, r5
//!   ret        r4
//! ```
//!
//! Operands are written by their kind (`Arg`): `r12`, `-5`, `#12`, `2`, and branch targets as a label or `.+3` / `.-2` (in instructions, from the
//! branch itself).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use crate::{Arg, Fmt, Insn, InsnError, Op};

/// Where and why assembly text was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AsmError {
    /// 1-based line.
    pub line: usize,
    pub message: String,
}

impl core::fmt::Display for AsmError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Which bits a text operand goes to, by format and position.
#[derive(Clone, Copy)]
enum Field {
    D,
    A,
    B,
    /// `U`: `a` and `b` together.
    Wide,
}

impl Field {
    fn of(fmt: Fmt, i: usize) -> Self {
        match (fmt, i) {
            (Fmt::R | Fmt::I | Fmt::U, 0) | (Fmt::B, 2) => Self::D,
            (Fmt::R | Fmt::I, 1) | (Fmt::B, 0) => Self::A,
            (Fmt::U, _) => Self::Wide,
            _ => Self::B,
        }
    }

    fn get(self, w: Insn) -> u32 {
        match self {
            Self::D => w.d().into(),
            Self::A => w.a().into(),
            Self::B => w.b().into(),
            Self::Wide => w.imm32(),
        }
    }

    fn wide(self) -> bool {
        matches!(self, Self::Wide)
    }
}

/// The text form of instructions.
pub struct Asm;

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "operands are packed into 16- or 32-bit fields after their range is checked; pcs are far below 2^63"
)]
impl Asm {
    /// Disassembles `code`; branch targets get labels `L<pc>`.
    pub fn print(code: &[Insn]) -> Result<String, InsnError> {
        let mut targets = BTreeSet::new();
        for (pc, &w) in code.iter().enumerate() {
            let op = w.check()?;
            let spec = op.spec();
            for (i, arg) in spec.args().into_iter().enumerate() {
                if arg == Arg::Off {
                    let off = Self::signed(Field::of(spec.fmt(), i), w);
                    targets.insert(pc as i64 + off);
                }
            }
        }
        let mut out = String::new();
        for (pc, &w) in code.iter().enumerate() {
            if targets.contains(&(pc as i64)) {
                let _ = writeln!(out, "L{pc}:");
            }
            let op = w.check()?;
            let spec = op.spec();
            let name = spec.mnemonic();
            let operands = spec
                .args()
                .into_iter()
                .enumerate()
                .filter(|(_, a)| *a != Arg::None)
                .map(|(i, a)| {
                    let field = Field::of(spec.fmt(), i);
                    match a {
                        Arg::Reg => format!("r{}", field.get(w)),
                        Arg::Imm => Self::signed(field, w).to_string(),
                        Arg::Count => field.get(w).to_string(),
                        Arg::Pool => format!("#{}", field.get(w)),
                        Arg::Off => {
                            let to = pc as i64 + Self::signed(field, w);
                            if (0..=code.len() as i64).contains(&to) && targets.contains(&to) { format!("L{to}") } else { format!(".{:+}", Self::signed(field, w)) }
                        }
                        Arg::None => String::new(),
                    }
                })
                .collect::<Vec<_>>();
            if operands.is_empty() {
                let _ = writeln!(out, "  {name}");
            } else {
                let _ = writeln!(out, "  {name:<10} {}", operands.join(", "));
            }
        }
        Ok(out)
    }

    fn signed(field: Field, w: Insn) -> i64 {
        if field.wide() { i64::from(field.get(w) as i32) } else { i64::from(field.get(w) as u16 as i16) }
    }

    /// Assembles `text`.
    pub fn parse(text: &str) -> Result<Vec<Insn>, AsmError> {
        let mut labels = BTreeMap::new();
        let mut lines = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = raw.split(';').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            if let Some(label) = line.strip_suffix(':') {
                let label = label.trim();
                if !Self::is_label(label) {
                    return Err(AsmError { line: n + 1, message: format!("bad label `{label}`") });
                }
                if labels.insert(label.to_string(), lines.len()).is_some() {
                    return Err(AsmError { line: n + 1, message: format!("label `{label}` defined twice") });
                }
                continue;
            }
            lines.push((n + 1, line));
        }
        lines.iter().enumerate().map(|(pc, &(n, line))| Self::line(pc, line, &labels).map_err(|message| AsmError { line: n, message })).collect()
    }

    fn is_label(s: &str) -> bool {
        let mut c = s.chars();
        c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '.')
    }

    fn line(pc: usize, line: &str, labels: &BTreeMap<String, usize>) -> Result<Insn, String> {
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let op = Op::from_mnemonic(name).ok_or_else(|| format!("unknown instruction `{name}`"))?;
        let spec = op.spec();
        let words: Vec<&str> = if rest.trim().is_empty() { Vec::new() } else { rest.split(',').map(str::trim).collect() };
        let wanted: Vec<(usize, Arg)> = spec.args().into_iter().enumerate().filter(|(_, a)| *a != Arg::None).collect();
        if words.len() != wanted.len() {
            return Err(format!("`{name}` takes {} operands, found {}", wanted.len(), words.len()));
        }
        let (mut d, mut a, mut b) = (0u16, 0u16, 0u16);
        for (&(i, arg), word) in wanted.iter().zip(&words) {
            let field = Field::of(spec.fmt(), i);
            let v = Self::operand(arg, field.wide(), word, pc, labels)?;
            match field {
                Field::D => d = v as u16,
                Field::A => a = v as u16,
                Field::B => b = v as u16,
                Field::Wide => {
                    a = v as u16;
                    b = (v >> 16) as u16;
                }
            }
        }
        Ok(Insn::dab(op, d, a, b))
    }

    /// The operand's bits: 16 of them, or 32 for a `U` immediate.
    fn operand(arg: Arg, wide: bool, word: &str, pc: usize, labels: &BTreeMap<String, usize>) -> Result<u32, String> {
        let signed = |v: i64| -> Result<u32, String> {
            let (lo, hi) = if wide { (i64::from(i32::MIN), i64::from(i32::MAX)) } else { (i64::from(i16::MIN), i64::from(i16::MAX)) };
            if (lo..=hi).contains(&v) { Ok(if wide { v as i32 as u32 } else { u32::from(v as i16 as u16) }) } else { Err(format!("`{word}` is out of range")) }
        };
        let unsigned = |s: &str| -> Result<u32, String> {
            let v: u32 = s.parse().map_err(|_| format!("bad number `{word}`"))?;
            if wide || u16::try_from(v).is_ok() { Ok(v) } else { Err(format!("`{word}` is out of range")) }
        };
        match arg {
            Arg::Reg => {
                let n = word.strip_prefix('r').ok_or_else(|| format!("expected a register, found `{word}`"))?;
                let v: u16 = n.parse().map_err(|_| format!("bad register `{word}`"))?;
                Ok(v.into())
            }
            Arg::Imm => signed(word.parse::<i64>().map_err(|_| format!("bad immediate `{word}`"))?),
            Arg::Count => unsigned(word),
            Arg::Pool => unsigned(word.strip_prefix('#').ok_or_else(|| format!("expected a pool index `#n`, found `{word}`"))?),
            Arg::Off => {
                if let Some(rel) = word.strip_prefix('.') {
                    return signed(rel.parse::<i64>().map_err(|_| format!("bad offset `{word}`"))?);
                }
                let to = labels.get(word).ok_or_else(|| format!("unknown label `{word}`"))?;
                signed(*to as i64 - pc as i64)
            }
            Arg::None => Ok(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_instruction_round_trips() {
        for op in Op::ALL {
            let w = match op.spec().fmt() {
                Fmt::U => Insn::wide(op, 7, 0xFFFF_FFFE),
                Fmt::B => Insn::branch(op, 3, 0xFFFB, 0),
                _ => Insn::dab(op, 1, 2, 0xFFFD),
            };
            let w = masked(op, w);
            assert_eq!(w.check(), Ok(op));
            let text = Asm::print(&[w]).unwrap();
            assert_eq!(Asm::parse(&text).unwrap(), [w], "{op:?}: {text}");
        }
    }

    /// `w` with the fields `op` doesn't use cleared, as the assembler writes them.
    fn masked(op: Op, w: Insn) -> Insn {
        let spec = op.spec();
        let (mut d, mut a, mut b) = (0, 0, 0);
        for (i, arg) in spec.args().into_iter().enumerate() {
            if arg == Arg::None {
                continue;
            }
            match Field::of(spec.fmt(), i) {
                Field::D => d = w.d(),
                Field::A => a = w.a(),
                Field::B => b = w.b(),
                Field::Wide => {
                    a = w.a();
                    b = w.b();
                }
            }
        }
        Insn::dab(op, d, a, b)
    }

    #[test]
    fn labels_and_offsets() {
        let text = "\
L0:
  addi       r2, r2, 1
  jlt.ri     r2, 10, L0   ; loop
  call.named #3, 1, r5
  j          L5
  ret        r4
L5:
  ret        r5
";
        let code = Asm::parse(text).unwrap();
        assert_eq!(code.len(), 6);
        assert_eq!(code[1].off(), -1);
        assert_eq!(code[3].off(), 2);
        assert_eq!(code[1].imm16(), 10);
        assert_eq!(code[2].d(), 3);
        assert_eq!(Asm::parse(&Asm::print(&code).unwrap()).unwrap(), code);
    }

    #[test]
    fn rejects() {
        assert!(Asm::parse("add.r r1, r2, r3").is_err());
        assert_eq!(Insn::from_bits(Insn::dab(Op::Mov, 1, 2, 0).bits() | 1).check(), Err(InsnError::ReservedBits(Op::Mov)));
        assert!(Asm::parse("add r1, r2").is_err());
        assert!(Asm::parse("addi r1, r2, 40000").is_err());
        assert!(Asm::parse("j nowhere").is_err());
        assert!(Insn::from_bits(0xFFF0).check().is_err());
    }
}

impl Insn {
    /// Whether register `r` is one of the instruction's operands, or it is none that is known.
    pub fn names(self, r: u16) -> bool {
        self.op().is_none_or(|op| {
            let spec = op.spec();
            spec.args().into_iter().enumerate().any(|(i, arg)| arg == Arg::Reg && Field::of(spec.fmt(), i).get(self) == u32::from(r))
        })
    }
}
