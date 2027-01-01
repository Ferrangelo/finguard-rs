//! Convert saved `Otherhealth` and `Generictravel` categories to
//! `OtherHealth` and `GenericTravel`. Close the app first.
//!
//! Without flags it only lists the expenses it would change. `--apply` takes a backup and writes
//! the changes. See `finguard_rs_backend::category_rename`.

use finguard_rs_backend::category_rename::rename_categories;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let apply = match args.as_slice() {
        [] => false,
        [flag] if flag == "--apply" => true,
        _ => {
            eprintln!("Usage: rename_categories [--apply]");
            std::process::exit(2);
        }
    };
    match rename_categories(apply) {
        Ok(report) => {
            for (path, rows) in &report.files {
                println!("{} ({} to change)", path.display(), rows.len());
                for row in rows {
                    println!("  {row}");
                }
            }
            println!(
                "Category list ({} to change)",
                report.known_categories.len()
            );
            for category in &report.known_categories {
                println!("  {category}");
            }
            match (&report.backup_dir, report.applied) {
                (Some(_), _) => println!("Done: the changes above were written."),
                (None, true) => println!("Nothing needed changing."),
                (None, false) => println!("Dry run: nothing was changed."),
            }
        }
        Err(err) => {
            eprintln!("rename_categories: {err}");
            std::process::exit(1);
        }
    }
}
