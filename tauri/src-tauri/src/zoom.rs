//! Page zoom of the Linux desktop window, driven by Ctrl and `+`, `-`, `0`.
//!
//! Tauri's own `zoomHotkeysEnabled` steps by 20 percentage points and forgets the
//! level when the program exits, so the desktop window uses its own script
//! (`src/zoom.js`) instead. The script only maps keys to an [`Action`] and keeps
//! the saved level in the page's `localStorage`. The webview stores that in its own
//! data folder, outside the finguard data and config folders. Every rule about
//! levels sits here, so the script cannot disagree with the limits and the tests
//! cover them.

use serde::Deserialize;
use tauri::WebviewWindow;

/// The script that listens for the shortcuts. Add it to the desktop window only.
pub const INIT_SCRIPT: &str = include_str!("zoom.js");

const MIN_PERCENT: u32 = 50;
const MAX_PERCENT: u32 = 300;
const STEP_PERCENT: u32 = 10;
const DEFAULT_PERCENT: u32 = 100;

/// What the page asks for. `Keep` applies the saved level without changing it.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
  Keep,
  In,
  Out,
  Reset,
}

/// Read a level saved by an earlier run. A missing value, text that is not a
/// whole number, a number outside 50 to 300, or one that is not a multiple of
/// 10 means 100, so a damaged or hand edited value never sets an odd zoom.
fn parse_saved(saved: Option<&str>) -> u32 {
  saved
    .and_then(|text| text.trim().parse::<u32>().ok())
    .filter(|percent| (MIN_PERCENT..=MAX_PERCENT).contains(percent) && percent % STEP_PERCENT == 0)
    .unwrap_or(DEFAULT_PERCENT)
}

/// The level after `action`, starting from `saved`, never outside the limits.
fn next_percent(saved: Option<&str>, action: Action) -> u32 {
  let current = parse_saved(saved);
  match action {
    Action::Keep => current,
    Action::In => (current + STEP_PERCENT).min(MAX_PERCENT),
    Action::Out => current.saturating_sub(STEP_PERCENT).max(MIN_PERCENT),
    Action::Reset => DEFAULT_PERCENT,
  }
}

/// Scale the calling window's page and return the new level in percent, which
/// the page saves. Only the window that sent the call changes.
///
/// `saved` is the level the page last stored, as text. The message on stderr
/// lets a test of the running program see the new level.
#[tauri::command]
pub fn apply_zoom(
  window: WebviewWindow,
  saved: Option<String>,
  action: Action,
) -> Result<u32, String> {
  let percent = next_percent(saved.as_deref(), action);
  window
    .set_zoom(f64::from(percent) / 100.0)
    .map_err(|err| format!("Cannot zoom the page: {err}"))?;
  eprintln!("zoom {percent}%");
  Ok(percent)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn missing_or_invalid_saved_values_mean_100() {
    for saved in [
      None,
      Some(""),
      Some("abc"),
      Some("-10"),
      Some("1.5"),
      Some("40"),
      Some("310"),
    ] {
      assert_eq!(next_percent(saved, Action::Keep), 100, "{saved:?}");
    }
    // Inside the limits but not a multiple of 10 percent.
    assert_eq!(next_percent(Some("105"), Action::Keep), 100);
  }

  #[test]
  fn valid_saved_values_are_kept() {
    assert_eq!(next_percent(Some("50"), Action::Keep), 50);
    assert_eq!(next_percent(Some(" 170 "), Action::Keep), 170);
    assert_eq!(next_percent(Some("300"), Action::Keep), 300);
  }

  #[test]
  fn zoom_in_and_out_step_by_ten_points() {
    assert_eq!(next_percent(None, Action::In), 110);
    assert_eq!(next_percent(Some("110"), Action::In), 120);
    assert_eq!(next_percent(Some("120"), Action::Out), 110);
    assert_eq!(next_percent(None, Action::Out), 90);
  }

  #[test]
  fn levels_stop_at_the_limits() {
    assert_eq!(next_percent(Some("300"), Action::In), 300);
    assert_eq!(next_percent(Some("290"), Action::In), 300);
    assert_eq!(next_percent(Some("50"), Action::Out), 50);
    assert_eq!(next_percent(Some("60"), Action::Out), 50);
  }

  #[test]
  fn reset_returns_to_100() {
    assert_eq!(next_percent(Some("250"), Action::Reset), 100);
    assert_eq!(next_percent(Some("garbage"), Action::Reset), 100);
  }

  #[test]
  fn page_actions_deserialize_from_lowercase_names() {
    let actions: Vec<Action> =
      serde_json::from_str(r#"["keep","in","out","reset"]"#).expect("lowercase names parse");
    assert_eq!(
      actions,
      [Action::Keep, Action::In, Action::Out, Action::Reset]
    );
  }
}
