//! One-time conversion of saved category names to the spelling that
//! [`normalize_category_value`] gives them today.
//!
//! `OtherHealth` and `GenericTravel` joined its list after expenses had been
//! saved as `Otherhealth` and `Generictravel`. New rows get the new spelling,
//! but saved rows keep the old one, so each category would show up twice.
//! [`rename_categories`] converts the monthly expenses, the recurring
//! expenses, and the known categories.
//!
//! Every changed row and known category gets a change log entry, so a paired
//! phone receives the new spelling.
//!
//! The report lists the affected expenses, so its output is private data.

use std::path::PathBuf;

use polars::prelude::*;
use serde_json::{Map, Value};

use crate::config;
use crate::dbs_backup;
use crate::df_operations::{
    DetailedExpenses, ROW_ID_COLUMN, RecurringExpenses, normalize_category_value, row_json,
    write_parquet_atomic,
};
use crate::error::{Error, Result};
use crate::paths::{
    PARQUET_SUFFIX, RECURRING_EXPENSES_FILENAME, get_dbs_root, get_year_summary_path,
};
use crate::sync::{self, ChangeOp, ChangeTable, IncompleteReason};

/// Lowercase form of the names to convert. Every other category is left
/// exactly as saved.
const NAMES: &[&str] = &["otherhealth", "generictravel"];

/// What one [`rename_categories`] run found, or changed when `applied`.
#[derive(Debug, Default)]
pub struct CategoryRenameReport {
    /// Each file with a row to convert, and one line describing each such row.
    pub files: Vec<(PathBuf, Vec<String>)>,
    /// One line for each known category to convert.
    pub known_categories: Vec<String>,
    /// Copy of the data taken before the first write.
    pub backup_dir: Option<PathBuf>,
    /// Whether the changes were written.
    pub applied: bool,
}

struct PlannedWrite {
    path: PathBuf,
    table: ChangeTable,
    df: DataFrame,
    changed_rows: Vec<usize>,
    descriptions: Vec<String>,
}

/// The new spelling of `value`, or `None` when it needs no change.
fn renamed(value: &str) -> Option<String> {
    if !NAMES.contains(&value.to_lowercase().as_str()) {
        return None;
    }
    let canonical = normalize_category_value(value);
    (canonical != value).then_some(canonical)
}

/// Convert both category columns of `df`. Returns the new table and the
/// indexes of the rows that changed.
fn convert(df: &DataFrame) -> Result<(DataFrame, Vec<usize>)> {
    let mut converted = df.clone();
    let mut changed = vec![false; df.height()];
    for column in ["primary_category", "secondary_category"] {
        let values: Vec<Option<String>> = df
            .column(column)?
            .str()?
            .iter()
            .enumerate()
            .map(|(index, value)| {
                value.map(|value| match renamed(value) {
                    Some(new) => {
                        changed[index] = true;
                        new
                    }
                    None => value.to_string(),
                })
            })
            .collect();
        converted.with_column(Column::new(column.into(), values))?;
    }
    let rows = (0..changed.len()).filter(|&index| changed[index]).collect();
    Ok((converted, rows))
}

/// One line naming the expense at `index` and its category change.
fn describe(old: &DataFrame, new: &DataFrame, index: usize) -> Result<String> {
    let (old, new) = (row_json(old, index)?, row_json(new, index)?);
    let text = |row: &Map<String, Value>, column: &str| match row.get(column) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Null) | None => String::new(),
        Some(value) => value.to_string(),
    };
    // Recurring expenses have a day of the month instead of a date.
    let date = if old.contains_key("expense_date") {
        text(&old, "expense_date")
    } else {
        format!("day {}", text(&old, "expense_day"))
    };
    let mut line = format!(
        "{date}  {}  {} {}",
        text(&old, "expense_name"),
        text(&old, "expense_amount"),
        text(&old, "currency")
    );
    for column in ["primary_category", "secondary_category"] {
        let (before, after) = (text(&old, column), text(&new, column));
        if before != after {
            line.push_str(&format!("  {before} -> {after}"));
        }
    }
    Ok(line)
}

/// Find every saved use of the old spellings, and convert them when `apply`
/// is set. With `apply` unset, no data file changes.
///
/// # Errors
///
/// Returns [`Error::SyncLogLocked`] when the app is running. An unreadable
/// file stops the run before anything is written. If a write fails, the files
/// already written keep the new spelling, and a second run converts the rest.
pub fn rename_categories(apply: bool) -> Result<CategoryRenameReport> {
    // Holds the single writer lock, so the app cannot save during the run.
    let log = sync::shared_log()?;
    let dbs_root = get_dbs_root()?;
    let mut report = CategoryRenameReport {
        applied: apply,
        ..CategoryRenameReport::default()
    };
    let mut planned = Vec::new();
    let mut plan = |path: PathBuf, table: ChangeTable, df: &DataFrame| -> Result<()> {
        let (converted, changed_rows) = convert(df)?;
        if !changed_rows.is_empty() {
            let descriptions = changed_rows
                .iter()
                .map(|&index| describe(df, &converted, index))
                .collect::<Result<_>>()?;
            planned.push(PlannedWrite {
                path,
                table,
                df: converted,
                changed_rows,
                descriptions,
            });
        }
        Ok(())
    };

    let mut years: Vec<i32> = Vec::new();
    for entry in std::fs::read_dir(&dbs_root)? {
        let entry = entry?;
        if let Some(year) = entry.file_name().to_str().and_then(|n| n.parse().ok())
            && entry.path().is_dir()
        {
            years.push(year);
        }
    }
    years.sort_unstable();
    for year in years {
        for month in 1..=12u32 {
            let path = get_year_summary_path(year, &format!("{month:02}{PARQUET_SUFFIX}"))?;
            if path.exists() {
                let detailed = DetailedExpenses::from_path(&path)?;
                let table = ChangeTable::Expenses { year, month };
                plan(path, table, &detailed.expense_df)?;
            }
        }
        let path = get_year_summary_path(year, RECURRING_EXPENSES_FILENAME)?;
        if path.exists() {
            let recurring = RecurringExpenses::new(year)?;
            plan(path, ChangeTable::Recurring { year }, &recurring.df)?;
        }
    }

    let known = config::get_known_categories()?;
    let known_renames: Vec<(&str, String, String)> =
        [("primary", &known.primary), ("secondary", &known.secondary)]
            .into_iter()
            .flat_map(|(kind, names)| {
                names
                    .iter()
                    .filter_map(move |old| renamed(old).map(|new| (kind, old.clone(), new)))
            })
            .collect();

    report.files = planned
        .iter()
        .map(|write| (write.path.clone(), write.descriptions.clone()))
        .collect();
    report.known_categories = known_renames
        .iter()
        .map(|(kind, old, new)| format!("{kind}: {old} -> {new}"))
        .collect();
    if !apply || (planned.is_empty() && known_renames.is_empty()) {
        return Ok(report);
    }

    let backup_dir = dbs_backup::backup_dbs(&dbs_root, "before-category-rename", "Category rename")
        .map_err(|failure| {
            Error::InvalidArgument(format!(
                "the backup failed for {}, so nothing was changed: {}",
                failure.path.display(),
                failure.source
            ))
        })?;
    // Printed before the first write, so the path is known if a write fails.
    eprintln!("Backup written to {}", backup_dir.display());
    if !known_renames.is_empty() {
        let contents = serde_json::to_string_pretty(&known)?;
        std::fs::write(backup_dir.join("known_categories.json"), contents)?;
    }
    report.backup_dir = Some(backup_dir);

    let record = |table: &ChangeTable, row_id: &str, op: Result<ChangeOp>| -> Result<()> {
        if let Err(err) = op.and_then(|op| log.append(table.clone(), row_id, op)) {
            // The data is saved already, so the log must say it has a gap.
            sync::mark_log_incomplete(IncompleteReason::AppendFailed)?;
            return Err(err);
        }
        Ok(())
    };
    for write in &planned {
        write_parquet_atomic(&write.df, &write.path)?;
        let row_ids = write.df.column(ROW_ID_COLUMN)?.str()?;
        for &index in &write.changed_rows {
            // The loaders refuse a row without an ID.
            let row_id = row_ids.get(index).unwrap_or_default();
            let op = row_json(&write.df, index).map(|row| ChangeOp::Upsert { row });
            record(&write.table, row_id, op)?;
        }
    }
    for (kind, old, new) in &known_renames {
        let table = ChangeTable::KnownCategories;
        match config::add_known_category(new, kind) {
            Ok(()) => {
                let row = Map::new();
                record(
                    &table,
                    &format!("{kind}:{new}"),
                    Ok(ChangeOp::Upsert { row }),
                )?;
            }
            Err(Error::AlreadyExists(_)) => {}
            Err(err) => return Err(err),
        }
        config::remove_known_category(old, kind)?;
        record(&table, &format!("{kind}:{old}"), Ok(ChangeOp::Delete))?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Save a row the way the app did before the names joined the list.
    fn seed_old_spelling() -> String {
        let mut table = DetailedExpenses::new(2026, 3).unwrap();
        let row_id = table
            .add_row(
                "A",
                1,
                10.0,
                Some("Otherhealth"),
                "EUR",
                Some("Generictravel"),
            )
            .unwrap();
        table
            .add_row("B", 2, 20.0, Some("Housing"), "EUR", Some("Rent"))
            .unwrap();
        let mut df = table.expense_df.clone();
        df.with_column(Column::new(
            "primary_category".into(),
            &["Otherhealth", "Housing"],
        ))
        .unwrap();
        df.with_column(Column::new(
            "secondary_category".into(),
            &["Generictravel", "Rent"],
        ))
        .unwrap();
        write_parquet_atomic(&df, &table.expense_df_path).unwrap();
        config::add_known_category("Otherhealth", "primary").unwrap();
        row_id
    }

    fn column(name: &str) -> Vec<String> {
        let table = DetailedExpenses::new(2026, 3).unwrap();
        let values = table.expense_df.column(name).unwrap().str().unwrap();
        values.iter().flatten().map(str::to_string).collect()
    }

    /// A dry run changes nothing, an applied run converts only the two names
    /// and logs the row, and a second run finds nothing left.
    #[test]
    #[serial_test::serial]
    fn converts_only_the_listed_names() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: `serial` keeps other tests from reading these concurrently.
        unsafe {
            std::env::set_var("XDG_DATA_HOME", dir.path());
            std::env::set_var("XDG_CONFIG_HOME", dir.path());
            std::env::set_var("HOME", dir.path());
        }
        let row_id = seed_old_spelling();

        let report = rename_categories(false).unwrap();
        assert_eq!(report.files.len(), 1);
        let lines = &report.files[0].1;
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("2026-03-01  A  "));
        assert!(lines[0].contains("Otherhealth -> OtherHealth"));
        assert!(lines[0].contains("Generictravel -> GenericTravel"));
        assert_eq!(column("primary_category"), ["Otherhealth", "Housing"]);

        let report = rename_categories(true).unwrap();
        assert!(report.backup_dir.unwrap().is_dir());
        assert_eq!(column("primary_category"), ["OtherHealth", "Housing"]);
        assert_eq!(column("secondary_category"), ["GenericTravel", "Rent"]);
        assert_eq!(column(ROW_ID_COLUMN)[0], row_id);
        let known = config::get_known_categories().unwrap();
        assert!(known.primary.contains(&"OtherHealth".to_string()));
        assert!(!known.primary.contains(&"Otherhealth".to_string()));
        let entries = sync::read_log().unwrap().entries;
        assert!(entries.iter().any(|entry| {
            entry.row_id == row_id
                && matches!(&entry.op, ChangeOp::Upsert { row }
                    if row["secondary_category"] == "GenericTravel")
        }));

        let report = rename_categories(true).unwrap();
        assert!(report.files.is_empty());
        assert!(report.known_categories.is_empty());
    }
}
