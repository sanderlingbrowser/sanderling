use alloc::vec::Vec;

use j8framework::{Error, Scope, Value};

use crate::{Args, Installer};

struct Math;

type Unary = fn(f64) -> f64;

const UNARY: [(&str, Unary); 20] = [
    ("abs", libm::fabs),
    ("floor", libm::floor),
    ("ceil", libm::ceil),
    ("trunc", libm::trunc),
    ("sqrt", libm::sqrt),
    ("cbrt", libm::cbrt),
    ("exp", libm::exp),
    ("expm1", libm::expm1),
    ("log", libm::log),
    ("log2", libm::log2),
    ("log10", libm::log10),
    ("log1p", libm::log1p),
    ("sin", libm::sin),
    ("cos", libm::cos),
    ("tan", libm::tan),
    ("asin", libm::asin),
    ("acos", libm::acos),
    ("atan", libm::atan),
    ("sign", Math::sign),
    ("round", Math::round),
];

impl Math {
    fn sign(x: f64) -> f64 {
        if x.is_nan() || x == 0.0 { x } else { x.signum() }
    }

    /// Halves go up; what rounds to zero from below stays negative.
    fn round(x: f64) -> f64 {
        let f = libm::floor(x);
        if x - f >= 0.5 { libm::copysign(f + 1.0, x) } else { f }
    }

    fn unary<'scope, const N: usize>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok((UNARY[N].1)(a.to_number(args.at(0))?).into())
    }

    fn unary1<'scope, const N: usize>(_: &mut Scope<'scope, '_>, _: Value<'scope>, v: Value<'scope>) -> Option<Value<'scope>> {
        match v.kind() {
            j8framework::ValueKind::Number(x) => Some((UNARY[N].1)(x).into()),
            _ => None,
        }
    }

    fn extreme2<'scope>(a: &mut Scope<'scope, '_>, x: Value<'scope>, y: Value<'scope>, max: bool) -> Option<Value<'scope>> {
        if !matches!((x.kind(), y.kind()), (j8framework::ValueKind::Number(_), j8framework::ValueKind::Number(_))) {
            return None;
        }
        Self::extreme(a, &[x, y], max).ok()
    }

    fn max2<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, x: Value<'scope>, y: Value<'scope>) -> Option<Value<'scope>> {
        Self::extreme2(a, x, y, true)
    }

    fn min2<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, x: Value<'scope>, y: Value<'scope>) -> Option<Value<'scope>> {
        Self::extreme2(a, x, y, false)
    }

    fn pow<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let (x, y) = (args.at(0), args.at(1));
        a.binary(j8framework::BinaryOp::Exp, x, y)
    }

    fn atan2<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(libm::atan2(a.to_number(args.at(0))?, a.to_number(args.at(1))?).into())
    }

    fn extreme<'scope>(a: &mut Scope<'scope, '_>, args: &[Value<'scope>], max: bool) -> Result<Value<'scope>, Error> {
        let mut acc = if max { f64::NEG_INFINITY } else { f64::INFINITY };
        for &v in args {
            let x = a.to_number(v)?;
            let better = if x.is_nan() || acc.is_nan() {
                true
            } else if x == acc {
                (x == 0.0) && (x.is_sign_positive() == max)
            } else {
                (x > acc) == max
            };
            if better {
                acc = if acc.is_nan() { acc } else { x };
            }
        }
        Ok(acc.into())
    }

    fn max<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::extreme(a, args, true)
    }

    fn min<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::extreme(a, args, false)
    }

    fn hypot<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let mut sides = Vec::with_capacity(args.len());
        for &v in args {
            sides.push(libm::fabs(a.to_number(v)?));
        }
        if sides.contains(&f64::INFINITY) {
            return Ok(f64::INFINITY.into());
        }
        if sides.iter().any(|x| x.is_nan()) {
            return Ok(f64::NAN.into());
        }
        let longest = sides.iter().copied().fold(0.0, f64::max);
        if longest == 0.0 {
            return Ok(0.0.into());
        }
        // Measured against the longest side, so that no square overflows, and summed with what each addition rounds away.
        let (mut sum, mut lost) = (0.0, 0.0);
        for x in sides {
            let part = x / longest;
            let next = part * part - lost;
            let total = sum + next;
            lost = (total - sum) - next;
            sum = total;
        }
        Ok((libm::sqrt(sum) * longest).into())
    }
}

impl<'scope> Installer<'_, 'scope> {
    /// A function of `Math`, which machine code may know what to do for.
    pub(crate) fn math_method(&mut self, math: j8framework::JsObject<'scope>, name: &str, f: j8framework::NativeFn, length: u32) {
        match j8framework::Reads::of_math(name) {
            Some((reads, _)) => {
                let f = self.context.reading_native(self.mc, f, name, length, reads);
                math.define(self.mc, name, j8framework::Property::hidden(f.into()));
            }
            None => self.method(math, name, f, length),
        }
    }
    pub(crate) fn math(&mut self) {
        let m = self.plain();
        let unary: [j8framework::NativeFn; UNARY.len()] = [
            Math::unary::<0>,
            Math::unary::<1>,
            Math::unary::<2>,
            Math::unary::<3>,
            Math::unary::<4>,
            Math::unary::<5>,
            Math::unary::<6>,
            Math::unary::<7>,
            Math::unary::<8>,
            Math::unary::<9>,
            Math::unary::<10>,
            Math::unary::<11>,
            Math::unary::<12>,
            Math::unary::<13>,
            Math::unary::<14>,
            Math::unary::<15>,
            Math::unary::<16>,
            Math::unary::<17>,
            Math::unary::<18>,
            Math::unary::<19>,
        ];
        for ((name, _), f) in UNARY.iter().zip(unary) {
            self.math_method(m, name, f, 1);
        }
        self.direct(Math::unary::<0>, j8framework::FastCall::A1(Math::unary1::<0>), j8framework::FastOut::Number);
        self.direct(Math::unary::<1>, j8framework::FastCall::A1(Math::unary1::<1>), j8framework::FastOut::Number);
        self.direct(Math::unary::<2>, j8framework::FastCall::A1(Math::unary1::<2>), j8framework::FastOut::Number);
        self.direct(Math::unary::<19>, j8framework::FastCall::A1(Math::unary1::<19>), j8framework::FastOut::Number);
        self.direct(Math::unary::<4>, j8framework::FastCall::A1(Math::unary1::<4>), j8framework::FastOut::Number);
        self.method(m, "pow", Math::pow, 2);
        self.method(m, "atan2", Math::atan2, 2);
        self.math_method(m, "max", Math::max, 2);
        self.math_method(m, "min", Math::min, 2);
        self.direct(Math::max, j8framework::FastCall::A2(Math::max2), j8framework::FastOut::Number);
        self.direct(Math::min, j8framework::FastCall::A2(Math::min2), j8framework::FastOut::Number);
        self.method(m, "hypot", Math::hypot, 2);
        // Without a conversion they run no script.
        macro_rules! quick {
            ($($name:literal $f:expr),*) => {
                $(self.quick(m, $name, |a, this, args| if args.iter().all(|v| matches!(v.kind(), j8framework::ValueKind::Number(_))) { $f(a, this, args).ok() } else { None });)*
            };
        }
        quick!("cbrt" Math::unary::<5>, "exp" Math::unary::<6>, "expm1" Math::unary::<7>, "log" Math::unary::<8>, "log2" Math::unary::<9>, "log10" Math::unary::<10>, "log1p" Math::unary::<11>);
        quick!("sin" Math::unary::<12>, "cos" Math::unary::<13>, "tan" Math::unary::<14>, "asin" Math::unary::<15>, "acos" Math::unary::<16>, "atan" Math::unary::<17>, "sign" Math::unary::<18>);
        quick!("pow" Math::pow, "atan2" Math::atan2, "hypot" Math::hypot);
        for (name, v) in [
            ("PI", core::f64::consts::PI),
            ("E", core::f64::consts::E),
            ("LN2", core::f64::consts::LN_2),
            ("LN10", core::f64::consts::LN_10),
            ("LOG2E", core::f64::consts::LOG2_E),
            ("LOG10E", core::f64::consts::LOG10_E),
            ("SQRT2", core::f64::consts::SQRT_2),
            ("SQRT1_2", core::f64::consts::FRAC_1_SQRT_2),
        ] {
            self.fixed(m, name, v.into());
        }
        self.set(self.context.global, "Math", m.into());
    }
}
