//! Counts how often the judge is wrong about tests/cases.txt, or another file like that:
//! `cases model.safetensors vocab.txt [cases.txt]`.
use sanderling_focus::{Judge, LIMIT, Page, model::Model};
use url::Url;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let model = || {
        let list = std::fs::read_to_string(args.get(2)?).unwrap();
        Model::from_published(&std::fs::read(&args[1]).unwrap(), &list)
    };
    let other = args.get(3).filter(|one| *one != "-v");
    let cases = match other {
        Some(path) => std::fs::read_to_string(path).unwrap(),
        None => include_str!("../tests/cases.txt").to_owned(),
    };
    let mut judge = Judge::new(model(), "");
    let mut split = "";
    let mut all: Vec<(String, bool, Option<f32>)> = vec![];
    for line in cases.lines().skip(1) {
        if let Some(task) = line.strip_prefix("# ") {
            let (kind, task) = task.split_once(": ").unwrap();
            split = kind;
            println!("== {task}");
            judge = Judge::new(model(), if kind == "any" { "essay on the causes of World War 1" } else { task });
        } else if let Some((sign, rest)) = line.split_once(' ') {
            let mut parts = rest.splitn(2, " | ");
            let url = Url::parse(&format!("https://{}", parts.next().unwrap())).unwrap();
            let rest = parts.next().unwrap_or("");
            let (title, about) = rest.rsplit_once(" | ").unwrap_or((rest.trim_end_matches(" | "), ""));
            let fits = sign == "+";
            let page = Page { url, title: title.into(), about: about.into() };
            let closeness = judge.closeness(&page);
            let wrong = closeness.is_none_or(|one| one >= LIMIT) != fits;
            if wrong || args.iter().any(|arg| arg == "-v") {
                println!("{} {sign} {closeness:.3?} {title}", if wrong { "WRONG" } else { "     " });
            }
            all.push((split.into(), fits, closeness));
        }
    }
    for limit in [-0.1, -0.08, -0.06, -0.04, -0.02, 0.0, 0.02, 0.04] {
        for split in ["dev", "test"] {
            let count = |fits: bool| {
                let those = all.iter().filter(|one| (one.0 == split || one.0 == "any") && one.1 == fits);
                let (mut wrong, mut count) = (0, 0);
                for one in those { count += 1; wrong += usize::from(one.2.is_none_or(|one| one >= limit) != fits); }
                format!("{wrong} of {count}")
            };
            print!("{limit:5} {split}: stopped wrongly {}, passed wrongly {}   ", count(true), count(false));
        }
        println!();
    }
}
