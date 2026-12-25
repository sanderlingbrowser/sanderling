use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast_visit::Visit;
use oxc_parser::config::TokensParserConfig;
use oxc_parser::{Kind, Parser};
use oxc_span::SourceType;

use j8bytecode::Unit;
use j8framework::{CodeKind, Source};

use super::{Nesting, Scan};
use crate::js::MAX_LEVELS;
use crate::{Compile, DebugInfo};

#[derive(Default)]
struct Depth {
    now: usize,
    max: usize,
}

impl<'a> Visit<'a> for Depth {
    fn enter_node(&mut self, _: AstKind<'a>) {
        self.now += 1;
        self.max = self.max.max(self.now);
    }

    fn leave_node(&mut self, _: AstKind<'a>) {
        self.now -= 1;
    }
}

/// Nodes of the tree in one level: a statement with its expression, call and arguments.
const NODES_PER_LEVEL: usize = 8;

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else if p.extension().is_some_and(|x| x == "js" || x == "mjs") {
            out.push(p);
        }
    }
}

/// What is wrong with the scan of `text`, compared with what the parser makes of it.
fn wrong(text: &str, kind: SourceType) -> Option<String> {
    let allocator = Allocator::default();
    let ret = Parser::new(&allocator, text, kind).with_config(TokensParserConfig).parse();
    if ret.fatal_error {
        return None;
    }
    let mut scan = Scan::new(text);
    let nesting = scan.run();
    let theirs: Vec<usize> = ret.tokens.iter().filter(|t| t.kind() == Kind::RegExp).map(|t| t.start() as usize).collect();
    let known = matches!(nesting, Nesting::Known(_));
    if if known { theirs != scan.patterns } else { !theirs.starts_with(&scan.patterns) } {
        return Some(format!("regular expressions at {theirs:?}, found at {:?}, {nesting:?}", scan.patterns));
    }
    let mut depth = Depth::default();
    depth.visit_program(&ret.program);
    let (Nesting::Known(n) | Nesting::Loose(n)) = nesting;
    (depth.max > NODES_PER_LEVEL * (n + 2)).then(|| format!("{} nodes deep, taken for {nesting:?}", depth.max))
}

fn with_stack<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    std::thread::scope(|s| std::thread::Builder::new().stack_size(1 << 30).spawn_scoped(s, f).unwrap().join().unwrap())
}

#[test]
fn agrees_with_the_parser_on_test262() {
    let mut all = Vec::new();
    let root = std::env::var_os("J8_NESTING_FILES").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/test262/test"), PathBuf::from);
    files(&root, &mut all);
    let (mut loose, mut bad) = (0, Vec::new());
    with_stack(|| {
        for p in &all {
            let Ok(text) = std::fs::read_to_string(p) else { continue };
            loose += usize::from(matches!(Nesting::of(&text), Nesting::Loose(_)));
            for kind in [SourceType::script(), SourceType::mjs()] {
                if let Some(w) = wrong(&text, kind) {
                    bad.push(format!("{}: {w}", p.display()));
                    break;
                }
            }
        }
    });
    println!("{} files, {loose} loose", all.len());
    assert!(bad.is_empty(), "{} of {}:\n{}", bad.len(), all.len(), bad[..bad.len().min(40)].join("\n"));
}

/// What nests: what is repeated before, in the middle and after.
const STEPS: [(&str, &str, &str); 48] = [
    ("(", "1", ")"),
    ("[", "", "]"),
    ("{", "", "}"),
    ("!", "1", ""),
    ("typeof ", "1", ""),
    ("new ", "a", ""),
    ("1+", "1", ""),
    ("a=", "1", ""),
    ("a?", "1", ":1"),
    ("a?1:", "1", ""),
    ("()=>", "1", ""),
    ("async()=>", "1", ""),
    ("async x=>{", "", "}"),
    ("a.b(", "", ")"),
    ("a.\\u0275b(\\u{275}c,", "", ")"),
    ("a", "", ".b"),
    ("a", "", "()"),
    ("a", "", "?.[0]"),
    ("a", "", "``"),
    ("`${", "1", "}`"),
    ("if(a)", "b", ""),
    ("if(a)b;else ", "b", ""),
    ("if(a){}else ", "b", ""),
    ("for(;;)", "b", ""),
    ("for(a of b)", "b", ""),
    ("while(a)", "b", ""),
    ("do ", "b;", "while(a);"),
    ("with(a)", "b", ""),
    ("l:", "b", ""),
    ("if(a)b,", "b", ""),
    ("try{}finally{", "", "}"),
    ("if(a)if(a)if(a)try{}catch{", "", "}"),
    ("if(a)if(a)if(a)b,function\nf(){", "", "}"),
    ("(function(){", "", "})"),
    ("(class{[", "1", "](){}})"),
    ("(class extends ", "a", "{})"),
    ("({a:", "1", "})"),
    ("({if(a){", "", "}})"),
    ("/[)]/.a(", "1", ")"),
    ("a[')'](", "1", ")"),
    ("a/*)*/(", "1", ")"),
    ("a//)\n(", "1", ")"),
    ("(a)/b/(", "1", ")"),
    ("({}/b/(", "1", "))"),
    ("[function(){}/b/(", "1", ")]"),
    ("if(a)/)/.a(function(){", "", "})"),
    ("{}/)/.a(function(){", "", "})"),
    ("a=>{}\n/)/.a(function(){", "", "})"),
];

fn nested((open, middle, close): (&str, &str, &str), n: usize) -> String {
    if open == "a" { format!("a{}", close.repeat(n)) } else { format!("{}{middle}{}", open.repeat(n), close.repeat(n)) }
}

/// Every way to nest without end is seen, also with what hides it before each step.
#[test]
fn nesting_of_any_kind_is_seen() {
    const N: usize = 300;
    let bad: Vec<String> = with_stack(|| {
        let mut bad = Vec::new();
        for step in STEPS {
            let (open, text) = (step.0, nested(step, N));
            let (Nesting::Known(n) | Nesting::Loose(n)) = Nesting::of(&text);
            if n < N {
                bad.push(format!("{open}: {:?}", Nesting::of(&text)));
            }
            bad.extend(wrong(&text, SourceType::script()).map(|w| format!("{open}: {}", w.chars().take(200).collect::<String>())));
        }
        bad
    });
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// What only follows something else does not nest in it.
#[test]
fn flat_text_is_not_taken_to_nest() {
    let flat = [
        "a(1);",
        "a(1)\n",
        "a.\\u0275b(\\u{275}c);",
        "a.\\u0069f(1);",
        "var a\\u0275={\\u0275b:1};",
        "a,",
        "function f(){}",
        "class A{}\n",
        "if(a){b}else{c}",
        "if(a)b;else c;",
        "for(;;){}",
        "var a=1;",
        "let {b}=a\n",
        "case_:{}",
        "a=[1,2,3];",
        "a={b:1,c(){},get d(){return 1}};",
        "/a(b)/.test(a);",
        "a=b/c;",
        "a=b(of/c.d,from/2)/as;",
        "for(of of of/a);",
        "for(a of/[/)]/.b);",
        "// (((\n",
        "/* ((( */",
        "'(((';",
        "`(((`;",
        "`${a}`;",
        "if(a)/x/.test(b);",
        "function f(){}/x/.test(a);",
        "try{a()}catch(e){b()}finally{c()}",
        "switch(a){case 1:b;break;default:c}",
    ];
    for text in flat {
        let nesting = Nesting::of(&text.repeat(1000));
        assert!(matches!(nesting, Nesting::Known(n) if n < 20), "{text}: {nesting:?}");
    }
}

/// Text that nests as deeply as is let through is compiled, or refused with an error, and does not overflow the stack made for it.
#[test]
fn the_stack_is_enough_at_the_limit() {
    let only = std::env::var("J8_NESTING_STEP").ok();
    std::thread::scope(|s| {
        for part in STEPS.chunks(STEPS.len().div_ceil(6)) {
            s.spawn(|| {
                for &step in part.iter().filter(|s| only.as_ref().is_none_or(|o| s.0 == o)) {
                    let per = 1000 * MAX_LEVELS / of(&nested(step, 1000));
                    let n = per - per / 50;
                    let text = nested(step, n);
                    let levels = of(&text);
                    assert!(levels <= MAX_LEVELS && levels > MAX_LEVELS / 2, "{}: {levels}", step.0);
                    let began = std::time::Instant::now();
                    let r = Unit::compile(&Source { text: &text, file: "deep.js" }, CodeKind::Script, DebugInfo::default());
                    println!("{:?} x {n}: {} in {:?}", step.0, r.map_or_else(|e| e.to_string().chars().take(80).collect(), |_| "compiled".to_owned()), began.elapsed());
                }
            });
        }
    });
}

fn of(text: &str) -> usize {
    let (Nesting::Known(n) | Nesting::Loose(n)) = Nesting::of(text);
    n
}

/// However many statements stand one behind the other, they do not nest.
#[test]
fn statements_in_a_row_do_not_nest() {
    let statements = [
        "{}",
        "{} ",
        "{}\n",
        ";",
        "f();",
        "f()\n",
        "'a'\n",
        "1\n",
        "`a`;",
        "/a/;",
        "{}/a/;",
        "{}(1);",
        "{}[1];",
        "{}`a`;",
        "{}+1;",
        "{}'a';",
        "if (a) {}",
        "if (a) b; ",
        "if (a) {} else {}",
        "if (a) {} else if (b) {} else c;",
        "while (a) {}",
        "while (a) b; ",
        "do {} while (a);",
        "do {} while (a)\n",
        "do b; while (a);",
        "do while (a) b; while (c);",
        "for (;;) {}",
        "for (a of b) {}",
        "for (a in b) c; ",
        "with (a) {}",
        "switch (a) { case 1: {} default: {} }",
        "try {} catch {}",
        "try {} catch (a) {} finally {}",
        "function f() {}",
        "function* f() {} {}",
        "async function f() {}",
        "class A {}\n",
        "var a = {}\n",
        "var a = {}; {}",
        "a: {}",
        "a: while (b) {}",
        "x = () => {}\n",
        "x = () => {}\n{}",
        "x = function () {}\n",
        "x = class {}\n",
        "x = a ? {} : {}\n",
        "return\n",
        "yield\n",
        "case 1: return\n",
        "/* a */ {}",
        "{} // a\n",
        "x = `${a}`\n",
    ];
    for s in statements {
        for around in ["", "function f() { ", "x = { f() { "] {
            // Whether braces in a method are a block is not known, nor then what a `/` behind them is
            if around.starts_with('x') && s == "{}/a/;" {
                assert!(matches!(Nesting::of(&format!("{around}{s}")), Nesting::Loose(_)));
                continue;
            }
            let of = |n: usize| match Nesting::of(&format!("{around}{}", s.repeat(n))) {
                Nesting::Known(n) => n,
                Nesting::Loose(_) => panic!("{s:?} is not known"),
            };
            assert_eq!(of(10), of(1_000), "{around}{s:?}");
        }
    }
}

/// Each of these does nest, however much of it could be taken for statements in a row.
#[test]
fn statements_inside_others_nest() {
    let cases = [
        ("{", ""),
        ("if (a) ", "b"),
        ("if (a) {} else ", "b"),
        ("if (a) {} /* c */ else ", "b"),
        ("while (a) ", "b"),
        ("do ", "b"),
        ("do while (a) ", "b"),
        ("for (;;) ", "b"),
        ("a: ", "b"),
        ("with (a) ", "{}"),
    ];
    for (s, end) in cases {
        let n = match Nesting::of(&(s.repeat(1_000) + end)) {
            Nesting::Known(n) | Nesting::Loose(n) => n,
        };
        assert!(n >= 1_000, "{s:?}: {n}");
    }
    // The condition of a `do` is inside those around it
    let tail = format!("{}b; while ({}a{});", "do ".repeat(1_000), "(".repeat(1_000), ")".repeat(1_000));
    assert!(matches!(Nesting::of(&tail), Nesting::Known(2_000..)));
}

/// Text may end anywhere.
#[test]
fn any_text_can_be_scanned() {
    let whole =
        "#!a\n/\\a[(/g; 'a\\\r\n'; \"\\\u{2028}\"; `a\\``; `${`\\${{}}`}`; a /* \u{2029} */ ?.[1] ?? .5e1 <!-- x\n--> \\u0061 class A extends {} { #a = 1 } \u{FEFF}é do {} while (a) => ...x @";
    for from in (0..whole.len()).filter(|&i| whole.is_char_boundary(i)) {
        for to in (from..=whole.len()).filter(|&i| whole.is_char_boundary(i)) {
            Nesting::of(&whole[from..to]);
            for end in ["\\", "'\\", "\"", "`\\", "/\\", "/[", "/*", "/", "${", "?", "\u{E9}"] {
                Nesting::of(&format!("{}{end}", &whole[from..to]));
            }
        }
    }
}
