use std::{env, fs, hint::black_box, time::Instant};

#[derive(Debug, Eq, PartialEq)]
struct HidingFilter<'a> {
    sites: &'a str,
    selector: &'a str,
    is_exception: bool,
}

type Classify = for<'a> fn(&'a str) -> Option<Option<HidingFilter<'a>>>;

fn timing(lines: &[&str], classify: Classify) -> u128 {
    let started = Instant::now();
    for &line in lines {
        black_box(classify(black_box(line)));
    }
    started.elapsed().as_nanos()
}

fn main() {
    let texts: Vec<_> = env::args().skip(1).map(|path| fs::read_to_string(path).unwrap()).collect();
    let lines: Vec<_> = texts.iter().flat_map(|text| text.lines()).map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['!', '['])).collect();
    for &line in &lines {
        assert_eq!(stock::hiding_filter(line), candidate::hiding_filter(line), "{line:?}");
    }
    let pieces = ["", "##", "#@#", "#?#", "#$#", "#%#", "#@?#", "#@$#", "#$?#",
                  "#", "/", "|", "$", "é", "☀", "test", ":style(", "##+js(", ":has-text("];
    for a in pieces {
        for b in pieces {
            for c in pieces {
                let line = format!("{a}{b}{c}");
                assert_eq!(stock::hiding_filter(&line), candidate::hiding_filter(&line), "{line:?}");
            }
        }
    }
    println!("{} bundled rules compared exactly; {} contain no hash.", lines.len(), lines.iter().filter(|s| !s.contains('#')).count());
    println!("{} additional mixed-marker and Unicode inputs compared exactly.", pieces.len().pow(3));
    let scanners: [Classify; 2] = [stock::hiding_filter, candidate::hiding_filter];
    for scan in scanners {
        timing(&lines, scan);
    }
    for round in 0..16 {
        for i in [round % 2, 1 - round % 2] {
            println!("{round},{i},{}", timing(&lines, scanners[i]));
        }
    }
}
