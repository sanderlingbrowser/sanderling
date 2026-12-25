use crate::ValueKind;
use core::cmp::Ordering;

use num_bigint::BigInt;
use num_traits::{FromPrimitive, One, Signed, ToPrimitive, Zero};

use crate::{BigIntData, BinaryOp, Error, ErrorKind, Hint, JsBigInt, Scope, Value};

/// The most bits a BigInt has. Its arithmetic cannot be stopped half way: at this size the slowest operation still ends in a fraction of a second.
const MAX_BITS: u64 = 1 << 20;
/// The digits below which the heap does not count them.
const SMALL_BITS: u64 = 512;

#[derive(Clone, Copy, Debug)]
pub enum Numeric<'scope> {
    Number(f64),
    BigInt(JsBigInt<'scope>),
}

impl<'scope> Scope<'scope, '_> {
    /// A BigInt known to be small: a machine word, or one the program's text spells out.
    pub fn bigint(&self, b: BigInt) -> Value<'scope> {
        Value::BigInt(self.mc.alloc(BigIntData(b, None)))
    }

    /// A BigInt a program computed: a RangeError past `MAX_BITS` or when the heap cannot hold it.
    pub fn try_bigint(&self, b: BigInt) -> Result<Value<'scope>, Error> {
        let bits = b.bits();
        if bits > MAX_BITS {
            return Err(self.bigint_too_big());
        }
        let charge = if bits > SMALL_BITS { Some(self.try_charge_external(usize::try_from(bits / 8).unwrap_or(usize::MAX)).ok_or_else(|| self.bigint_too_big())?) } else { None };
        Ok(Value::BigInt(self.mc.alloc(BigIntData(b, charge))))
    }

    #[cold]
    fn bigint_too_big(&self) -> Error {
        self.throw(ErrorKind::Range, "Maximum BigInt size exceeded")
    }

    /// The digits of `b` in radix `radix`.
    pub fn bigint_text(&self, b: &BigInt, radix: u32) -> Result<alloc::string::String, Error> {
        let n = Self::words(b);
        self.work(n * n / 8)?;
        Ok(b.to_str_radix(radix))
    }

    fn words(b: &BigInt) -> usize {
        usize::try_from(b.bits() / 64).unwrap_or(usize::MAX)
    }

    /// The work of `a` words times `b` words.
    fn product_work(a: usize, b: usize) -> usize {
        a.max(b) * a.min(b).isqrt() / 2
    }

    pub fn to_numeric(&mut self, v: Value<'scope>) -> Result<Numeric<'scope>, Error> {
        if let Some(x) = v.as_number() {
            return Ok(Numeric::Number(x));
        }
        match (self.to_primitive(v, Hint::Number)?).kind() {
            ValueKind::BigInt(b) => Ok(Numeric::BigInt(b)),
            p => Ok(Numeric::Number(self.to_number(p.into())?)),
        }
    }

    pub fn to_bigint(&mut self, v: Value<'scope>) -> Result<BigInt, Error> {
        match (self.to_primitive(v, Hint::Number)?).kind() {
            ValueKind::BigInt(b) => Ok(b.0.clone()),
            ValueKind::Bool(t) => Ok(BigInt::from(u8::from(t))),
            ValueKind::String(s) => Self::parse_bigint(&s).ok_or_else(|| self.throw(ErrorKind::Syntax, &alloc::format!("Cannot convert {} to a BigInt", &**s))),
            other => {
                let what = self.describe(other.into());
                Err(self.throw(ErrorKind::Type, &alloc::format!("Cannot convert {what} to a BigInt")))
            }
        }
    }

    /// `BigInt.asIntN` and `BigInt.asUintN`.
    pub fn truncate_bigint(&self, b: &BigInt, bits: u64, signed: bool) -> Result<Value<'scope>, Error> {
        // More bits than it has change nothing, but for a negative one made unsigned
        if bits > MAX_BITS + 1 {
            return if signed || !b.is_negative() { self.try_bigint(b.clone()) } else { Err(self.bigint_too_big()) };
        }
        self.work(Self::words(b))?;
        self.try_bigint(Self::wrap_bigint(b, bits, signed))
    }

    pub fn wrap_bigint(b: &BigInt, bits: u64, signed: bool) -> BigInt {
        if bits == 0 {
            return BigInt::zero();
        }
        let m = BigInt::one() << bits;
        let mut r = ((b % &m) + &m) % &m;
        if signed && r >= (BigInt::one() << (bits - 1)) {
            r -= m;
        }
        r
    }

    pub fn to_index(&mut self, v: Value<'scope>) -> Result<usize, Error> {
        if v == Value::Undefined {
            return Ok(0);
        }
        let n = self.to_integer_or_infinity(v)?;
        if !(0.0..=crate::MAX_SAFE_INTEGER).contains(&n) {
            return Err(self.throw(ErrorKind::Range, "Invalid index"));
        }
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked to be in [0, 2^53 − 1]")]
        Ok(n as usize)
    }

    pub fn increment(&mut self, v: Value<'scope>, delta: i8) -> Result<Value<'scope>, Error> {
        if let Some(x) = v.as_number() {
            return Ok((x + f64::from(delta)).into());
        }
        Ok(match self.to_numeric(v)? {
            Numeric::Number(x) => (x + f64::from(delta)).into(),
            Numeric::BigInt(b) => {
                self.work(Self::words(&b.0) / 4)?;
                self.try_bigint(&b.0 + BigInt::from(delta))?
            }
        })
    }

    pub fn parse_bigint(s: &str) -> Option<BigInt> {
        let t = s.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}');
        if t.is_empty() {
            return Some(BigInt::zero());
        }
        // Longer text spells no BigInt there can be, whatever its radix
        if t.len() as u64 > MAX_BITS + 2 {
            return None;
        }
        let radix = match t.get(..2) {
            Some("0x" | "0X") => 16,
            Some("0o" | "0O") => 8,
            Some("0b" | "0B") => 2,
            _ => 10,
        };
        if radix == 10 {
            let (neg, digits) = match t.as_bytes()[0] {
                b'-' => (true, &t[1..]),
                b'+' => (false, &t[1..]),
                _ => (false, t),
            };
            // A decimal digit is more than three bits
            if digits.is_empty() || digits.len() as u64 > MAX_BITS / 3 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let n = BigInt::parse_bytes(digits.as_bytes(), 10)?;
            return Some(if neg { -n } else { n });
        }
        let digits = &t.as_bytes()[2..];
        if digits.is_empty() || !digits.iter().all(|&c| char::from(c).is_digit(radix)) {
            return None;
        }
        BigInt::parse_bytes(digits, radix)
    }

    pub fn number_to_bigint(x: f64) -> Option<BigInt> {
        (x.is_finite() && libm::trunc(x) == x).then(|| BigInt::from_f64(x)).flatten()
    }

    pub(crate) fn cmp_bigint_number(a: &BigInt, x: f64) -> Option<Ordering> {
        if x.is_nan() {
            return None;
        }
        if x.is_infinite() {
            return Some(if x > 0.0 { Ordering::Less } else { Ordering::Greater });
        }
        let t = libm::trunc(x);
        let b = BigInt::from_f64(t)?;
        Some(match a.cmp(&b) {
            Ordering::Equal if x > t => Ordering::Less,
            Ordering::Equal if x < t => Ordering::Greater,
            o => o,
        })
    }

    pub(crate) fn numeric_order(&mut self, l: Value<'scope>, r: Value<'scope>) -> Result<Option<Ordering>, Error> {
        Ok(match (l.kind(), r.kind()) {
            (ValueKind::BigInt(a), ValueKind::String(s)) => Self::parse_bigint(&s).map(|b| a.0.cmp(&b)),
            (ValueKind::String(s), ValueKind::BigInt(b)) => Self::parse_bigint(&s).map(|a| a.cmp(&b.0)),
            _ => match (self.to_numeric(l)?, self.to_numeric(r)?) {
                (Numeric::Number(a), Numeric::Number(b)) => a.partial_cmp(&b),
                (Numeric::BigInt(a), Numeric::BigInt(b)) => Some(a.0.cmp(&b.0)),
                (Numeric::BigInt(a), Numeric::Number(x)) => Self::cmp_bigint_number(&a.0, x),
                (Numeric::Number(x), Numeric::BigInt(b)) => Self::cmp_bigint_number(&b.0, x).map(Ordering::reverse),
            },
        })
    }

    fn shift(&self, a: &BigInt, by: &BigInt, left: bool) -> Result<BigInt, Error> {
        let far = by.magnitude().to_u64().filter(|&n| n <= MAX_BITS);
        if left == by.is_negative() {
            return Ok(match far {
                Some(n) => a >> n,
                None if a.is_negative() => -BigInt::one(),
                None => BigInt::zero(),
            });
        }
        let n = match far {
            _ if a.is_zero() => 0,
            Some(n) if a.bits() + n <= MAX_BITS => n,
            _ => return Err(self.bigint_too_big()),
        };
        Ok(a << n)
    }

    pub(crate) fn bigint_binary(&self, op: BinaryOp, a: &BigInt, b: &BigInt) -> Result<Value<'scope>, Error> {
        let (x, y) = (Self::words(a), Self::words(b));
        self.work(match op {
            BinaryOp::Mul => Self::product_work(x, y),
            BinaryOp::Div | BinaryOp::Rem => y * x.saturating_sub(y) / 8,
            BinaryOp::Exp => 0,
            _ => x.max(y) / 4,
        })?;
        let r = match op {
            BinaryOp::Mul if a.bits() + b.bits() > MAX_BITS + 1 => return Err(self.bigint_too_big()),
            BinaryOp::Add => a + b,
            BinaryOp::Sub => a - b,
            BinaryOp::Mul => a * b,
            BinaryOp::Div | BinaryOp::Rem if b.is_zero() => return Err(self.throw(ErrorKind::Range, "Division by zero")),
            BinaryOp::Div => a / b,
            BinaryOp::Rem => a % b,
            BinaryOp::Exp => {
                if b.is_negative() {
                    return Err(self.throw(ErrorKind::Range, "Exponent must be non-negative"));
                }
                if a.is_zero() || a.abs().is_one() {
                    a.pow(b.to_u32().unwrap_or(if b.is_even() { 2 } else { 1 }))
                } else {
                    // The power has more than `(bits - 1) * e` bits
                    let e = b.to_u32().filter(|&e| (a.bits() - 1).saturating_mul(e.into()) < MAX_BITS).ok_or_else(|| self.bigint_too_big())?;
                    let half = usize::try_from(a.bits() * u64::from(e) / 128).unwrap_or(usize::MAX);
                    self.work(2 * Self::product_work(half, half))?;
                    a.pow(e)
                }
            }
            BinaryOp::BitAnd => a & b,
            BinaryOp::BitOr => a | b,
            BinaryOp::BitXor => a ^ b,
            BinaryOp::Shl => self.shift(a, b, true)?,
            BinaryOp::Shr => self.shift(a, b, false)?,
            BinaryOp::UShr => return Err(self.throw(ErrorKind::Type, "BigInts have no unsigned right shift, use >> instead")),
        };
        self.try_bigint(r)
    }
}

trait Parity {
    fn is_even(&self) -> bool;
}

impl Parity for BigInt {
    fn is_even(&self) -> bool {
        (self % BigInt::from(2)).is_zero()
    }
}
