//! Reads or edits a document, to try the code on real files:
//! `document read FILE`, or `document edit FILE OUTPUT EDITS_AS_JSON`.

use secret_files::documents;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bytes = std::fs::read(&args[1]).expect("a file that can be read");
    match args[0].as_str() {
        "read" => match documents::read(&bytes) {
            Ok(content) => {
                println!("{:?}", content.kind);
                for (title, text) in content.sections {
                    println!("== {title}\n{text}");
                }
            }
            Err(problem) => println!("problem: {problem}"),
        },
        "edit" => {
            let edits: Vec<documents::Edit> = serde_json::from_str(&args[3]).expect("valid edits");
            match documents::edit(&bytes, &edits) {
                Ok(new) => std::fs::write(&args[2], new).expect("a file that can be written"),
                Err(problem) => println!("problem: {problem}"),
            }
        }
        _ => panic!("read or edit"),
    }
}
