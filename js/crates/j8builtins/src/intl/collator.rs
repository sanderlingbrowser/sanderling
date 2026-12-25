use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::cmp::Ordering;

use icu_casemap::CaseMapper;
use icu_collator::options::{AlternateHandling, CaseLevel, CollatorOptions, Strength};
use icu_collator::{CollatorBorrowed, CollatorPreferences};
use icu_locale_core::extensions::unicode::Value as Keyword;
use icu_locale_core::preferences::extensions::unicode::keywords::{CollationCaseFirst, CollationNumericOrdering, CollationType};
use icu_locale_core::{LanguageIdentifier, Locale};
use icu_provider::prelude::*;
use j8framework::{Error, ErrorKind, JsObject, Scope, Value};
use writeable::Writeable;

use super::locale::{ExtKey, LocaleData, Options, Tags, choices};

use super::service::{Hosted, Service, TARGET_SLOT};
use crate::Args;

choices! {
    Usage { Sort = "sort", Search = "search" }
    Sensitivity { Base = "base", Accent = "accent", Case = "case", Variant = "variant" }
    CaseFirst { Upper = "upper", Lower = "lower", False = "false" }
}

const KEY_COLLATION: usize = 0;
const KEY_CASE_FIRST: usize = 1;
const KEY_NUMERIC: usize = 2;

const DEFAULT_COLLATION: &str = "default";

const COLLATION_TYPES: [&str; 12] = ["compat", "dict", "emoji", "eor", "phonebk", "phonetic", "pinyin", "searchjl", "stroke", "trad", "unihan", "zhuyin"];

pub(crate) struct Collation<'d> {
    collator: CollatorBorrowed<'d>,
    settings: Settings,
    plain: Option<Plain>,
}

/// What a script asks a collator for.
#[derive(Clone, PartialEq)]
struct Asked {
    requested: Vec<Locale>,
    usage: Usage,
    /// The collation, whether upper or lower case comes first, and whether digits count as numbers.
    overrides: [Option<String>; 3],
    sensitivity: Sensitivity,
    ignore_punctuation: Option<bool>,
}

/// A collator that was made for `localeCompare`, for what was asked and the host's locale then.
struct Recent {
    host: Option<String>,
    asked: Asked,
    collation: Rc<Collation<'static>>,
}

thread_local!(static RECENT: RefCell<Vec<Recent>> = const { RefCell::new(Vec::new()) });

/// The order of the printable ASCII characters. Each stands for itself in the languages of [`Self::LANGUAGES`], and nothing but case is
/// between two of them that are alike.
struct Plain {
    /// By character, from 1 on, the same for both cases of a letter. 0: not one of them.
    ranks: [u8; 128],
}

impl Plain {
    /// Those whose rules for ASCII are the usual ones. In others, two letters may count as one.
    const LANGUAGES: [&'static str; 7] = ["en", "de", "es", "fr", "it", "nl", "pt"];

    fn new(collator: &CollatorBorrowed<'_>) -> Self {
        let mut all: Vec<char> = (' '..='~').filter(|c| !c.is_ascii_uppercase()).collect();
        let mut text = [0; 1];
        all.sort_by(|x, y| collator.compare(x.encode_utf8(&mut text), y.encode_utf8(&mut [0; 1])));
        let mut ranks = [0; 128];
        for (rank, c) in (1..).zip(all) {
            ranks[c as usize] = rank;
            ranks[c.to_ascii_uppercase() as usize] = rank;
        }
        Self { ranks }
    }

    /// None if it takes more to know which is first, because of another character in one of the texts.
    fn compare(&self, x: &str, y: &str) -> Option<Ordering> {
        let rank = |c: u8| self.ranks.get(usize::from(c)).copied().filter(|&rank| rank > 0);
        // The next character may belong to this one, as accents do.
        let alone = |rest: &[u8]| rest.first().is_none_or(|&c| rank(c).is_some());
        let (x, y) = (x.as_bytes(), y.as_bytes());
        let mut case = Ordering::Equal;
        for (i, (&c, &d)) in x.iter().zip(y).enumerate() {
            let order = rank(c)?.cmp(&rank(d)?);
            if order.is_ne() {
                return (alone(&x[i + 1..]) && alone(&y[i + 1..])).then_some(order);
            }
            // Lower case comes first.
            case = case.then(d.cmp(&c));
        }
        let common = x.len().min(y.len());
        (alone(&x[common..]) && alone(&y[common..])).then(|| x.len().cmp(&y.len()).then(case))
    }
}

#[derive(Clone)]
struct Settings {
    locale: String,
    usage: Usage,
    sensitivity: Sensitivity,
    ignore_punctuation: bool,
    collation: String,
    numeric: bool,
    case_first: CaseFirst,
}

struct CollatorData;

impl LocaleData for CollatorData {
    const KEYS: &'static [ExtKey] = &[ExtKey::Collation, ExtKey::CaseFirst, ExtKey::Numeric];

    fn default_value(key: ExtKey, _: &Locale) -> Option<String> {
        match key {
            ExtKey::CaseFirst | ExtKey::Numeric => Some(String::from("false")),
            _ => None,
        }
    }

    fn supports(key: ExtKey, value: &str, locale: &Locale) -> bool {
        match key {
            ExtKey::Collation => Collation::has_type(value, locale),
            ExtKey::CaseFirst => CaseFirst::try_from(value).is_ok(),
            ExtKey::Numeric => matches!(value, "true" | "false"),
            _ => false,
        }
    }
}

impl Collation<'_> {
    pub(crate) fn has_type(value: &str, locale: &Locale) -> bool {
        if matches!(value, "standard" | "search") || CollationType::try_from(&Keyword::try_from_str(value).unwrap_or_default()).is_err() {
            return false;
        }
        let Ok(attributes) = DataMarkerAttributes::try_from_str(value) else { return false };
        let data_locale = DataLocale::from(&locale.id);
        let mut metadata = DataRequestMetadata::default();
        metadata.silent = true;
        let req = DataRequest { id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, &data_locale), metadata };
        DataProvider::<icu_collator::provider::CollationMetadataV1>::load(&icu_collator::provider::Baked, req).is_ok()
    }

    pub(crate) fn types() -> &'static [&'static str] {
        &COLLATION_TYPES
    }

    pub(crate) fn valid_type(s: &str) -> bool {
        !s.is_empty() && s.split('-').all(|p| (3..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
    }

    pub(crate) fn new<'scope>(a: &mut Scope<'scope, '_>, locales: Value<'scope>, options: Value<'scope>) -> Result<Self, Error> {
        let asked = Asked::new(a, locales, options)?;
        Self::of(a, &asked)
    }

    fn of(a: &Scope<'_, '_>, asked: &Asked) -> Result<Self, Error> {
        let &Asked { ref requested, usage, ref overrides, sensitivity, ignore_punctuation } = asked;
        let resolved = Tags::resolve::<CollatorData>(a, requested, overrides);
        let collation = String::from(resolved.value(KEY_COLLATION).unwrap_or(DEFAULT_COLLATION));
        let numeric = resolved.value(KEY_NUMERIC) == Some("true");
        let case_first = resolved.value(KEY_CASE_FIRST).and_then(|c| CaseFirst::try_from(c).ok()).unwrap_or(CaseFirst::False);
        let mut prefs = CollatorPreferences::from(&Locale::from(resolved.locale.id.clone()));
        prefs.collation_type = match usage {
            Usage::Search => Some(CollationType::Search),
            Usage::Sort => Keyword::try_from_str(&collation).ok().and_then(|k| CollationType::try_from(&k).ok()),
        };
        prefs.numeric_ordering = Some(if numeric { CollationNumericOrdering::True } else { CollationNumericOrdering::False });
        prefs.case_first = Some(match case_first {
            CaseFirst::Upper => CollationCaseFirst::Upper,
            CaseFirst::Lower => CollationCaseFirst::Lower,
            CaseFirst::False => CollationCaseFirst::False,
        });
        let mut opts = CollatorOptions::default();
        opts.strength = Some(match sensitivity {
            Sensitivity::Base | Sensitivity::Case => Strength::Primary,
            Sensitivity::Accent => Strength::Secondary,
            Sensitivity::Variant => Strength::Tertiary,
        });
        opts.case_level = Some(if sensitivity == Sensitivity::Case { CaseLevel::On } else { CaseLevel::Off });
        opts.alternate_handling = ignore_punctuation.map(|i| if i { AlternateHandling::Shifted } else { AlternateHandling::NonIgnorable });
        let collator = CollatorBorrowed::try_new(prefs, opts).map_err(|_| a.throw(ErrorKind::Range, "Unsupported collator options"))?;
        let ignore_punctuation = collator.resolved_options().alternate_handling == AlternateHandling::Shifted;
        let usual = usage == Usage::Sort && collation == DEFAULT_COLLATION && !numeric && case_first == CaseFirst::False && sensitivity == Sensitivity::Variant && !ignore_punctuation;
        let plain = (usual && Plain::LANGUAGES.contains(&resolved.locale.id.language.as_str())).then(|| Plain::new(&collator));
        Ok(Self { plain, collator, settings: Settings { locale: resolved.tag(), usage, sensitivity, ignore_punctuation, collation, numeric, case_first } })
    }

    pub(crate) fn compare(&self, x: &str, y: &str) -> f64 {
        match self.plain.as_ref().and_then(|plain| plain.compare(x, y)).unwrap_or_else(|| self.collator.compare(x, y)) {
            Ordering::Less => -1.0,
            Ordering::Equal => 0.0,
            Ordering::Greater => 1.0,
        }
    }
}

impl Asked {
    fn new<'scope>(a: &mut Scope<'scope, '_>, locales: Value<'scope>, options: Value<'scope>) -> Result<Self, Error> {
        let requested = Tags::list(a, locales)?;
        let options = Options::coerce(a, options)?;
        let usage = options.choice(a, "usage")?.unwrap_or(Usage::Sort);
        options.matcher(a)?;
        let collation = options.text(a, "collation")?;
        if collation.as_deref().is_some_and(|c| !Collation::valid_type(c)) {
            return Err(a.throw(ErrorKind::Range, "Invalid collation"));
        }
        let numeric = options.boolean(a, "numeric")?.map(|b| String::from(if b { "true" } else { "false" }));
        let case_first: Option<CaseFirst> = options.choice(a, "caseFirst")?;
        let overrides = [collation, case_first.map(|c| String::from(c.name())), numeric];
        let sensitivity = options.choice(a, "sensitivity")?.unwrap_or(Sensitivity::Variant);
        let ignore_punctuation = options.boolean(a, "ignorePunctuation")?;
        Ok(Self { requested, usage, overrides, sensitivity, ignore_punctuation })
    }

    /// The collator for it. Programs sort with `localeCompare`, so the last ones are kept.
    fn collation(self, a: &Scope<'_, '_>) -> Result<Rc<Collation<'static>>, Error> {
        const KEPT: usize = 4;
        let host = a.platform.locale();
        let found = RECENT.with_borrow(|recent| recent.iter().find(|r| r.asked == self && r.host == host).map(|r| Rc::clone(&r.collation)));
        if let Some(found) = found {
            return Ok(found);
        }
        let collation = Rc::new(Collation::of(a, &self)?);
        RECENT.with_borrow_mut(|recent| {
            if recent.len() == KEPT {
                recent.remove(0);
            }
            recent.push(Recent { host, asked: self, collation: Rc::clone(&collation) });
        });
        Ok(collation)
    }
}

impl Settings {
    fn resolved<'scope>(&self, a: &mut Scope<'scope, '_>) -> Result<Value<'scope>, Error> {
        let o = a.object();
        let fields: [(&str, Value<'scope>); 7] = [
            ("locale", a.string(&self.locale).into()),
            ("usage", a.string(self.usage.name()).into()),
            ("sensitivity", a.string(self.sensitivity.name()).into()),
            ("ignorePunctuation", self.ignore_punctuation.into()),
            ("collation", a.string(&self.collation).into()),
            ("numeric", self.numeric.into()),
            ("caseFirst", a.string(self.case_first.name()).into()),
        ];
        for (k, v) in fields {
            Tags::put(a, o, k, v)?;
        }
        Ok(o.into())
    }
}

pub(crate) struct Collators;

impl Collators {
    pub(crate) fn construct<'scope>(a: &mut Scope<'scope, '_>, ctor: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let proto = Hosted::proto(a, ctor, this);
        let c = Collation::new(a, args.at(0), args.at(1))?;
        Ok(Hosted::alloc(a, Service::Collator(Box::new(c)), proto).into())
    }

    fn with<'scope, R>(a: &Scope<'scope, '_>, this: Value<'scope>, method: &str, f: impl FnOnce(&Collation<'_>) -> R) -> Result<R, Error> {
        Hosted::with(a, this, |h| match &h.service {
            Service::Collator(c) => Some(f(c)),
            _ => None,
        })
        .ok_or_else(|| Hosted::incompatible(a, method))
    }

    fn compare_bound<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let target = Hosted::slot(f, TARGET_SLOT).unwrap_or_default();
        let x = a.to_string(args.at(0))?;
        let y = a.to_string(args.at(1))?;
        Ok(Self::with(a, target, "compare", |c| c.compare(&x, &y))?.into())
    }

    pub(crate) fn compare<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with(a, this, "get Intl.Collator.prototype.compare", |_| ())?;
        Hosted::bound(a, this, Self::compare_bound, 2).map(Value::from).ok_or_else(|| Hosted::incompatible(a, "compare"))
    }

    pub(crate) fn resolved_options<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let settings = Self::with(a, this, "Intl.Collator.prototype.resolvedOptions", |c| c.settings.clone())?;
        settings.resolved(a)
    }

    pub(crate) fn locale_compare<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        if this.is_nullish() {
            return Err(a.throw(ErrorKind::Type, "String.prototype.localeCompare called on null or undefined"));
        }
        let s = a.to_string(this)?;
        let t = a.to_string(args.at(0))?;
        let c = Asked::new(a, args.at(1), args.at(2))?.collation(a)?;
        Ok(c.compare(&s, &t).into())
    }
}

pub(crate) struct Cases;

/// Counts the code units of text written to it and fails past [`j8framework::MAX_STRING_LENGTH`]: how long a mapping's text is, found without making it.
struct UnitCount(usize);

impl core::fmt::Write for UnitCount {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0 = self.0.saturating_add(s.encode_utf16().count());
        if self.0 > j8framework::MAX_STRING_LENGTH { Err(core::fmt::Error) } else { Ok(()) }
    }
}

impl Cases {
    fn transform<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], upper: bool) -> Result<Value<'scope>, Error> {
        if this.is_nullish() {
            return Err(a.throw(ErrorKind::Type, "String.prototype.toLocaleUpperCase called on null or undefined"));
        }
        let s = a.to_string(this)?;
        let requested = Tags::list(a, args.at(0))?;
        if crate::string::Strings::has_case(&s, upper) {
            return Ok(s.into());
        }
        // Reading the machine's language costs more than most names do, and that it has no rules is plain to see.
        if requested.is_empty() && !a.platform.locale().is_some_and(|tag| tag.get(..2).is_some_and(|language| Self::has_rules(&language.to_ascii_lowercase()))) {
            return crate::string::Strings::case(a, s, upper);
        }
        let language = requested.first().map_or_else(|| Tags::default_locale(a).id.language, |l| l.id.language);
        if !Self::has_rules(language.as_str()) {
            return crate::string::Strings::case(a, s, upper);
        }
        let id = LanguageIdentifier::from(language);
        let mapper = CaseMapper::new();
        if s.utf16_len() > j8framework::MAX_STRING_LENGTH / 3 {
            let mut count = UnitCount(0);
            let fits = if upper { mapper.uppercase(s.as_str(), &id).write_to(&mut count) } else { mapper.lowercase(s.as_str(), &id).write_to(&mut count) };
            if fits.is_err() {
                return Err(a.string_too_long());
            }
        }
        crate::string::Strings::map_text(a, s, |t| if upper { mapper.uppercase_to_string(t, &id).into_owned() } else { mapper.lowercase_to_string(t, &id).into_owned() })
    }

    /// Whether a language has case mappings of its own (icu_casemap's `CaseMapLocale`); in all others a string maps as
    /// `toUpperCase` and `toLowerCase` do.
    fn has_rules(language: &str) -> bool {
        matches!(language, "az" | "el" | "hy" | "lt" | "nl" | "tr")
    }

    pub(crate) fn to_upper<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::transform(a, this, args, true)
    }

    pub(crate) fn to_lower<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::transform(a, this, args, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_texts_are_in_the_order_of_the_rules() {
        const OTHERS: [char; 6] = ['\u{301}', '\u{303}', 'é', 'ß', '\0', '\u{ad}'];
        for language in Plain::LANGUAGES {
            let locale = Locale::try_from_str(language).expect("a language");
            let mut options = CollatorOptions::default();
            options.strength = Some(Strength::Tertiary);
            let collator = CollatorBorrowed::try_new(CollatorPreferences::from(&locale), options).expect("a collator");
            let plain = Plain::new(&collator);
            let mut seed = 1u32;
            let mut next = |n: usize| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as usize % n
            };
            let mut known = 0;
            for round in 0..40_000 {
                // Few characters, so that texts begin alike.
                let from = b' ' + u8::try_from(next(90)).expect("less than 90");
                let mut text = || -> String {
                    let mut one = || match next(24) {
                        0 => OTHERS[next(OTHERS.len())],
                        1..=5 => char::from(b' ' + next(95) as u8),
                        n if round % 2 == 0 => char::from(b"aAbBcC"[n % 6]),
                        n => char::from(from + n as u8 % 5),
                    };
                    let len = 1 + one() as usize % 6;
                    (0..len).map(|_| one()).collect()
                };
                let (x, y) = (text(), text());
                if let Some(order) = plain.compare(&x, &y) {
                    known += 1;
                    assert_eq!(order, collator.compare(&x, &y), "{language}: {x:?} {y:?}");
                }
            }
            assert!(known > 20_000, "{known}");
        }
    }
}
