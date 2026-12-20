//! The Linux desktop program's differences from the Android app.
//!
//! The desktop program serves the same in-process backend as the phone, but it
//! uses the real data folders, `~/.local/share/finguard` and
//! `~/.config/finguard`, so the data and the phone pairing carry over. Docker
//! uses the same folders by default, which makes two programs able to open
//! them. The change log is protected by an exclusive file lock, and
//! [`start_backend`] takes it before anything else, so the program that starts
//! second shows a message and exits.
//!
//! Unlike Android, the desktop program does not redirect its data. Any
//! development run, including `cargo tauri dev`, must set `HOME`,
//! `XDG_DATA_HOME`, and `XDG_CONFIG_HOME` to a temporary folder first. In the
//! dev container the default folders hold a backup of the user's real records,
//! and startup alone (the row ID migration and the change log baseline) can
//! write to them.

use std::time::Duration;

use finguard_rs_backend::{row_id_migration, sync, sync_baseline, write_lock, Error};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, WebviewWindowBuilder};

use crate::zoom;

/// The message for a second start. It names the Docker version because that
/// is the usual holder of the lock.
const ALREADY_OPEN: &str = "Finguard is already open on this computer, or its Docker version is \
running. Close the other one, then start Finguard again. To stop the Docker version, run `docker \
compose down` in its folder.";

/// How long closing the window waits for a save or merge in progress.
///
/// Saving a foreign-currency expense looks up its exchange rate while holding
/// the write lock, and the lookup can try twice (a range request, then a
/// single-date request), each with a 10 second network timeout. A shorter wait
/// could end before that save writes, or while it writes.
const WRITE_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Run the startup steps of `backend/src/main.rs`, with one step in front:
/// take the change log lock, so a start that is refused migrates nothing.
///
/// Call it before the window opens and from a thread with no Tokio runtime
/// around it. On failure returns the text to show the user. A step that fails
/// may already have written files, but no later step ran.
pub fn start_backend() -> Result<axum::Router, String> {
  // `shared_log` keeps the lock for the life of the process.
  match sync::shared_log() {
    Ok(_) => {}
    Err(Error::SyncLogLocked { .. }) => return Err(ALREADY_OPEN.to_owned()),
    Err(err) => return Err(format!("Finguard cannot open its change log: {err}")),
  }

  // Release builds have no log plugin, so reports go to stderr.
  match row_id_migration::migrate_row_ids() {
    Ok(report) => eprintln!("{report}"),
    Err(err) => return Err(format!("The row ID migration failed: {err}")),
  }
  match sync_baseline::baseline_change_log() {
    Ok(report) => eprintln!("{report}"),
    Err(err) => {
      return Err(format!(
        "Recording the existing data in the change log failed: {err}"
      ))
    }
  }
  sync_baseline::settings_baseline_change_log()
    .map_err(|err| format!("Recording the settings in the change log failed: {err}"))?;

  Ok(finguard_rs_backend::api::router())
}

/// Tell the user why the program cannot start: print the text to stderr, then
/// show it in a modal message box. When GTK cannot start (no display), the
/// stderr line is the whole report.
pub fn show_startup_error(message: &str) {
  eprintln!("{message}");
  if gtk::init().is_err() {
    return;
  }
  use gtk::prelude::*;
  let dialog = gtk::MessageDialog::new(
    None::<&gtk::Window>,
    gtk::DialogFlags::MODAL,
    gtk::MessageType::Error,
    gtk::ButtonsType::Close,
    message,
  );
  dialog.set_title("Finguard");
  dialog.run();
}

/// Open the one window declared in `tauri.linux.conf.json`, which sets
/// `create: false` so Tauri does not open it before [`start_backend`] has
/// succeeded.
///
/// WebKitGTK drops `target="_blank"` links unless a new-window handler exists.
/// The handler denies every new window and hands `http` and `https` links to
/// the default browser. The window also gets the zoom shortcut script, which the
/// Android app does not get.
pub fn open_window(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
  let config = app
    .config()
    .app
    .windows
    .first()
    .ok_or("tauri.linux.conf.json declares no window")?;
  let window = WebviewWindowBuilder::from_config(app, config)?
    .initialization_script(zoom::INIT_SCRIPT)
    .on_new_window(|url, _features| {
      if matches!(url.scheme(), "http" | "https") {
        open_in_browser(url.as_str().to_owned());
      }
      NewWindowResponse::Deny
    })
    .build()?;
  compact_titlebar(&window.gtk_window()?);
  Ok(())
}

/// GTK style rules for the title bar that `tao` builds on Wayland, applied
/// only below a window that carries the `finguard-main` class, so the startup
/// message box keeps the theme's look.
const TITLEBAR_CSS: &str = "
window.finguard-main headerbar {
  min-height: 28px;
  padding: 0 4px;
  margin: 0;
}
window.finguard-main headerbar button.titlebutton {
  min-height: 0;
  min-width: 0;
  margin: 0 1px;
  padding: 2px 6px;
}
window.finguard-main headerbar separator.titlebutton {
  min-height: 0;
  margin: 0;
}
window.finguard-main headerbar .title {
  padding: 0;
  margin: 0;
}
";

/// Above the theme (200) and the user's own `gtk.css` (800), so the theme
/// cannot restore the tall title bar.
const TITLEBAR_CSS_PRIORITY: u32 = 900;

/// Shrink the title bar from the theme's 46 logical pixels to about 29.
///
/// On Wayland `tao` sets a `HeaderBar` as the title bar, and the window is
/// drawn with GTK's own decorations (X11 gets the window manager's title bar,
/// which this leaves alone). The stylesheet alone cannot go below about 38
/// pixels: the bar reserves a second line of height for a subtitle that this
/// app never sets, so the subtitle is turned off first.
fn compact_titlebar(window: &gtk::ApplicationWindow) {
  use gtk::prelude::*;
  let Some(header) = window
    .titlebar()
    .and_then(|bar| bar.downcast::<gtk::EventBox>().ok())
    .and_then(|event_box| event_box.child())
    .and_then(|child| child.downcast::<gtk::HeaderBar>().ok())
  else {
    return;
  };
  let Some(screen) = GtkWindowExt::screen(window) else {
    return;
  };
  let provider = gtk::CssProvider::new();
  if let Err(err) = provider.load_from_data(TITLEBAR_CSS.as_bytes()) {
    eprintln!("Cannot load the title bar style: {err}");
    return;
  }
  header.set_has_subtitle(false);
  window.style_context().add_class("finguard-main");
  gtk::StyleContext::add_provider_for_screen(&screen, &provider, TITLEBAR_CSS_PRIORITY);
}

/// Pass `url` to `xdg-open` as one argument, never through a shell. Runs on its
/// own thread because the event loop calls this and `xdg-open` can take a
/// moment; waiting on the child also reaps it.
fn open_in_browser(url: String) {
  std::thread::spawn(move || {
    if let Err(err) = std::process::Command::new("xdg-open").arg(&url).status() {
      eprintln!("Cannot start xdg-open to open a link: {err}");
    }
  });
}

/// Wait up to [`WRITE_DRAIN_TIMEOUT`] for a save or merge in progress, then
/// hold the write lock until the process exits. Call it when the app exits.
///
/// Ordinary saves rewrite a Parquet file in place, so exiting mid-save could
/// leave it damaged. The guard is leaked, so the lock is never released and a
/// queued save cannot start while the process exits. On a timeout the exit
/// goes ahead and a line on stderr says so.
pub fn finish_writes() {
  let waited = tauri::async_runtime::block_on(async {
    tokio::time::timeout(WRITE_DRAIN_TIMEOUT, write_lock::lock()).await
  });
  match waited {
    Ok(guard) => std::mem::forget(guard),
    Err(_) => eprintln!(
      "A save was still running after {} seconds. Exiting anyway.",
      WRITE_DRAIN_TIMEOUT.as_secs()
    ),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use axum::body::Body;
  use axum::http::Request;
  use tower::ServiceExt;

  #[test]
  fn app_version_comes_from_tauri_conf_json() {
    let conf: serde_json::Value =
      serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json parses");
    let linux: serde_json::Value = serde_json::from_str(include_str!("../tauri.linux.conf.json"))
      .expect("tauri.linux.conf.json parses");
    // A version here would override the one the Android app and the release
    // workflow read.
    assert!(linux.get("version").is_none());

    let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    assert_eq!(
      context.package_info().version.to_string(),
      conf["version"]
        .as_str()
        .expect("tauri.conf.json has a version")
    );
  }

  // One test owns every environment change, because tests share the process.
  #[test]
  fn start_backend_serves_and_sync_listener_survives_the_call() {
    let home = std::env::temp_dir().join(format!("finguard-desktop-test-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("temporary folder");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
      .expect("free port")
      .local_addr()
      .expect("local address")
      .port();
    std::env::set_var("HOME", &home);
    std::env::set_var("XDG_DATA_HOME", &home);
    std::env::set_var("XDG_CONFIG_HOME", &home);
    std::env::set_var("FINGUARD_SYNC_HOST", "127.0.0.1");
    std::env::set_var("FINGUARD_SYNC_PORT", port.to_string());

    let router = start_backend().expect("start_backend succeeds on an empty folder");

    let body = tauri::async_runtime::block_on(async {
      let request = Request::post("/api/sync/listen")
        .body(Body::empty())
        .expect("request");
      let response = router.oneshot(request).await.expect("response");
      assert!(
        response.status().is_success(),
        "status {}",
        response.status()
      );
      axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
    });
    let json: serde_json::Value = serde_json::from_slice(&body).expect("JSON body");
    assert_eq!(json["listening"], true, "{json}");

    // The accept loop runs on the long-lived Tauri runtime, so it outlives
    // the call that started it.
    std::net::TcpStream::connect(("127.0.0.1", port)).expect("the sync port accepts a connection");

    let _ = std::fs::remove_dir_all(&home);
  }
}
