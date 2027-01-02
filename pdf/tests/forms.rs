//! Fills in forms and looks at the file that comes out, by reading it again.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use std::{env, fs};

use sanderling_pdf::Worker;
use serde_json::{Value, json};

fn ask<T: Send + 'static>(
    question: impl FnOnce(Box<dyn FnOnce(Result<T, sanderling_pdf::Problem>) + Send>),
) -> T {
    let (answer, answers) = channel();
    question(Box::new(move |result| drop(answer.send(result))));
    answers.recv().unwrap().unwrap()
}

fn open(file: &[u8]) -> (Worker, usize) {
    let worker = Worker::start();
    worker.add(file.to_vec().into());
    worker.end();
    let password = env::var("FORM_PASSWORD").unwrap_or_default();
    let info: Value = serde_json::from_str(&ask(|answer| worker.open(password, answer))).unwrap();
    let pages = info["pages"].as_array().unwrap().len();
    (worker, pages)
}

/// The fields of all pages.
fn fields(worker: &Worker, pages: usize) -> Vec<Value> {
    let read = |page| -> Value {
        let (answer, answers) = channel();
        worker.read(page, 0, move |content| drop(answer.send(content)));
        let content = answers.recv().unwrap().unwrap_or_else(|_| "{}".to_owned());
        serde_json::from_str(&content).unwrap()
    };
    let pages = (0..pages).map(read);
    pages
        .filter_map(|mut page| page["fields"].as_array_mut().map(std::mem::take))
        .flatten()
        .collect()
}

fn fill(worker: &Worker, values: &Value) -> (Value, Arc<Vec<u8>>) {
    let unknown = ask(|answer| worker.fill(values.to_string(), answer));
    (
        serde_json::from_str(&unknown).unwrap(),
        ask(|answer| worker.file(answer)),
    )
}

fn value<'a>(fields: &'a [Value], key: &str) -> &'a Value {
    &fields.iter().find(|field| field["key"] == key).unwrap()["value"]
}

fn file(more: &str) -> Vec<u8> {
    let button = |state: &str, left: u32| {
        format!(
            "<< /Subtype /Widget /Parent 7 0 R /AS /Off /AP << /N << /{state} 10 0 R /Off 10 0 R >> >> /Rect [{left} 340 120 358] >>"
        )
    };
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /XFA (old) /Fields [4 0 R 5 0 R 6 0 R 7 0 R 11 0 R] >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R 8 0 R 9 0 R 11 0 R] >>".to_owned(),
        "<< /Subtype /Widget /FT /Tx /T (name) /TU (Your name) /V (Dunlin) /MaxLen 40 /Rect [72 500 300 520] >>".to_owned(),
        "<< /Subtype /Widget /FT /Ch /Ff 131072 /T (bird) /V (a) /Opt [[(a) (Dunlin)] [(b) (Knot)]] /Rect [72 370 300 390] >>".to_owned(),
        "<< /Subtype /Widget /FT /Btn /T (agreed) /AP << /N << /Yes#20sir 10 0 R >> >> /Rect [72 300 90 318] >>".to_owned(),
        "<< /FT /Btn /Ff 32768 /T (legs) /Kids [8 0 R 9 0 R] >>".to_owned(),
        button("One", 72),
        button("Two", 102),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 9 9] /Length 7 >>\nstream\n0 0 m S\nendstream".to_owned(),
        format!("<< /Subtype /Widget /FT /Tx /T (fixed) /Ff 1 /Rect [72 200 300 220] >>{more}"),
    ];
    let mut file = b"%PDF-1.7\n".to_vec();
    for (index, object) in objects.iter().enumerate() {
        file.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    // Without a table, as some files are. The reader looks for the objects itself.
    file.extend(b"trailer\n<< /Size 12 /Root 1 0 R >>\n%%EOF\n");
    file
}

#[test]
fn what_was_filled_in_is_in_the_file() {
    let original = file("");
    let (worker, pages) = open(&original);
    let before = fields(&worker, pages);
    // What can only be read is none of them.
    assert_eq!(before.len(), 5, "{before:?}");
    assert_eq!(value(&before, "name"), "Dunlin");
    assert_eq!(before[0]["label"], "Your name");
    assert_eq!(before[0]["most"], 40);
    assert_eq!(value(&before, "agreed"), "Off");
    assert_eq!(
        before[1]["choices"],
        json!([["a", "Dunlin"], ["b", "Knot"]])
    );

    let values =
        json!({ "name": "Zoë (the 1st)", "bird": "b", "agreed": "Yes sir", "legs": "Two" });
    let (unknown, filled) = fill(&worker, &values);
    assert_eq!(unknown, json!([]));
    assert!(!filled.windows(4).any(|part| part == b"/XFA"));
    // Both the same program and one that opens the copy see it.
    let (other, pages) = open(&filled);
    for after in [fields(&worker, pages), fields(&other, pages)] {
        assert_eq!(after.len(), 5);
        for (key, wanted) in values.as_object().unwrap() {
            assert_eq!(value(&after, key), wanted);
        }
    }

    // A later filling starts from the file as it came.
    let (unknown, _) = fill(&worker, &json!({ "name": "漢字", "no such field": "1" }));
    assert_eq!(unknown, json!(["name"]));
    let after = fields(&worker, pages);
    assert_eq!(value(&after, "name"), "漢字");
    assert_eq!(value(&after, "bird"), "a");
    let (_, same) = fill(&worker, &json!({}));
    assert_eq!(*same, original);
}

#[test]
fn signed_files_are_left_alone() {
    let signed = String::from_utf8(file("")).unwrap();
    let signed = signed.replace(
        "/FT /Tx /T (fixed)",
        "/FT /Sig /V << /Type /Sig >> /T (fixed)",
    );
    let (worker, pages) = open(signed.as_bytes());
    assert!(fields(&worker, pages).is_empty());
}

/// Fields that share one endless list, and choices that share one endless text.
#[test]
fn what_would_take_hours_is_given_up() {
    let started = Instant::now();
    let more = format!("\nendobj\n13 0 obj\n({})", "a".repeat(2_000_000));
    let many = (14..3014).map(|id| format!("\nendobj\n{id} 0 obj\n<< /T (x) /Kids 3014 0 R >>"));
    let more = format!(
        "{more}{}\nendobj\n3014 0 obj\n[{}]",
        many.collect::<String>(),
        "null ".repeat(200_000)
    );
    let slow = String::from_utf8(file(&more)).unwrap();
    let ids: String = (14..3014).map(|id| format!("{id} 0 R ")).collect();
    let slow = slow.replace("/Fields [", &format!("/Fields [{ids}"));
    let (worker, _) = open(slow.as_bytes());
    drop(worker);

    let choices = "13 0 R ".repeat(5000);
    let slow = String::from_utf8(file(&more)).unwrap();
    let slow = slow.replace("/Opt [", &format!("/Opt [{choices}"));
    let (worker, pages) = open(slow.as_bytes());
    assert!(!fields(&worker, pages).is_empty());
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
}

/// Fills in every field of the files in the folder `FORM_FILES` and writes them to `FORM_RESULTS`,
/// with the values beside them, for looking at them with other programs.
#[test]
#[ignore = "needs FORM_FILES and FORM_RESULTS"]
fn files_of_a_folder() {
    let results = std::path::PathBuf::from(env::var("FORM_RESULTS").unwrap());
    for entry in fs::read_dir(env::var("FORM_FILES").unwrap())
        .unwrap()
        .flatten()
    {
        let name = entry.file_name().into_string().unwrap();
        let bytes = fs::read(entry.path()).unwrap();
        let done = std::panic::catch_unwind(|| {
            let (worker, pages) = open(&bytes);
            let fields = fields(&worker, pages);
            let answer = |field: &Value| {
                let value = match field["kind"].as_str().unwrap() {
                    "text" => {
                        let most = field["most"]
                            .as_u64()
                            .filter(|most| *most > 0)
                            .unwrap_or(30);
                        json!(
                            "Größe 1234 of a bird with wings"
                                .chars()
                                .take(most as usize)
                                .collect::<String>()
                        )
                    }
                    "choice" => field["choices"]
                        .as_array()
                        .and_then(|all| all.last())
                        .map_or(json!(""), |last| last[0].clone()),
                    _ => field["on"].clone(),
                };
                (field["key"].as_str().unwrap().to_owned(), value)
            };
            let values = Value::Object(fields.iter().map(answer).collect());
            if fields.is_empty() {
                return 0;
            }
            let (_, filled) = fill(&worker, &values);
            fs::write(results.join(&name), &*filled).unwrap();
            fs::write(results.join(format!("{name}.json")), values.to_string()).unwrap();
            fields.len()
        });
        println!("{name}: {done:?}");
    }
}
