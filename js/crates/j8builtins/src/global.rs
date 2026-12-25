use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Error, Scope, Value};

use crate::{Args, Installer};

struct Global;

impl Global {
    fn log<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let parts = args.iter().map(|&v| a.to_string(v).map(|s| String::from(&**s))).collect::<Result<Vec<_>, _>>()?;
        a.platform.print(&parts.join(" "));
        Ok(Value::Undefined)
    }

    fn is_nan<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_number(args.at(0))?.is_nan().into())
    }

    fn is_finite<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_number(args.at(0))?.is_finite().into())
    }

    fn parse_int<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        const DECIMAL: u32 = 10;
        const HEX: u32 = 16;
        let s = a.to_string(args.at(0))?;
        let mut t = s.trim_start();
        let negative = t.starts_with('-');
        if t.starts_with(['-', '+']) {
            t = &t[1..];
        }
        let mut radix = match args.at(1).kind() {
            ValueKind::Undefined => 0,
            r => a.to_int32(Value::from(r))?.cast_unsigned(),
        };
        if (radix == 0 || radix == HEX) && (t.starts_with("0x") || t.starts_with("0X")) {
            t = &t[2..];
            radix = HEX;
        }
        if radix == 0 {
            radix = DECIMAL;
        }
        if !(2..=36).contains(&radix) {
            return Ok(f64::NAN.into());
        }
        let digits: Vec<u32> = t.chars().map_while(|c| c.to_digit(radix)).collect();
        if digits.is_empty() {
            return Ok(f64::NAN.into());
        }
        let n = digits.iter().fold(0.0, |acc, &d| acc * f64::from(radix) + f64::from(d));
        Ok((if negative { -n } else { n }).into())
    }

    fn parse_float<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = a.to_string(args.at(0))?;
        let t = s.trim_start();
        for (inf, x) in [("Infinity", f64::INFINITY), ("+Infinity", f64::INFINITY), ("-Infinity", f64::NEG_INFINITY)] {
            if t.starts_with(inf) {
                return Ok(x.into());
            }
        }
        let end = (1..=t.len()).rev().find(|&i| t.is_char_boundary(i) && t[..i].bytes().all(|c| c.is_ascii_digit() || b"+-.eE".contains(&c)) && t[..i].parse::<f64>().is_ok());
        Ok(end.map_or(f64::NAN, |i| t[..i].parse().unwrap_or(f64::NAN)).into())
    }
}

impl Installer<'_, '_> {
    pub(crate) fn global(&mut self) {
        let g = self.context.global;
        self.set(g, "globalThis", g.into());
        for (name, v) in [("undefined", Value::Undefined), ("NaN", f64::NAN.into()), ("Infinity", f64::INFINITY.into())] {
            g.define(self.mc, name, j8framework::Property { slot: j8framework::Slot::Data(v), enumerable: false, writable: false, configurable: false });
        }
        let console = self.plain();
        self.method(console, "log", Global::log, 0);
        self.set(g, "console", console.into());
        self.method(g, "isNaN", Global::is_nan, 1);
        self.method(g, "isFinite", Global::is_finite, 1);
        self.method(g, "parseInt", Global::parse_int, 2);
        self.method(g, "parseFloat", Global::parse_float, 1);
    }
}
