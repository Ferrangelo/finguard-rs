//! The Android app and the Linux desktop program: the finguard backend and
//! the finguard page in one process, with no network port between them.
//! [`api_bridge`] carries the page's API calls over Tauri's IPC.
//!
//! The two differ in startup. Android redirects the backend to the app's
//! private folder and starts it in a background task. The desktop program
//! starts the backend first, keeps the real data folders, and opens its
//! window only once that succeeded (see [`desktop`]).

mod api_bridge;
#[cfg(desktop)]
mod desktop;
#[cfg(desktop)]
mod zoom;

use api_bridge::ApiBackend;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
  // The desktop backend starts before Tauri does, so a refused start shows
  // its message box and exits without ever opening a window.
  #[cfg(desktop)]
  let router = match desktop::start_backend() {
    Ok(router) => router,
    Err(message) => {
      desktop::show_startup_error(&message);
      std::process::exit(1);
    }
  };

  let built = tauri::Builder::default()
    .plugin(api_bridge::init())
    .invoke_handler(tauri::generate_handler![
      api_bridge::api_request,
      #[cfg(desktop)]
      zoom::apply_zoom
    ])
    .setup(|app| {
      // The gate goes in first. Tauri has already built the window declared
      // in tauri.conf.json by the time this hook runs, so the page can call
      // the API while the startup task below is still working, and
      // `api_request` needs something to wait on from the first call.
      let (startup, ready) = api_bridge::startup_channel();
      app.manage(ready);

      if cfg!(debug_assertions) {
        app.handle().plugin(
          tauri_plugin_log::Builder::default()
            .level(log::LevelFilter::Info)
            .build(),
        )?;
      }

      // The desktop window is not declared to Tauri (`create: false`), so
      // this is the first moment the page can call the API.
      #[cfg(desktop)]
      {
        startup.publish(ApiBackend::Ready(router));
        if let Err(err) = desktop::open_window(app.handle()) {
          desktop::show_startup_error(&format!("Finguard cannot open its window: {err}"));
          std::process::exit(1);
        }
      }

      // `spawn_blocking`, because the migration and the change log baseline
      // each scan every Parquet file in every year folder and must not hold
      // up the event loop.
      #[cfg(mobile)]
      {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn_blocking(move || {
          startup.publish(start_backend(&handle));
        });
      }
      Ok(())
    })
    .build(tauri::generate_context!());

  #[cfg(desktop)]
  let app = match built {
    Ok(app) => app,
    Err(err) => {
      desktop::show_startup_error(&format!("Finguard cannot start: {err}"));
      std::process::exit(1);
    }
  };
  #[cfg(mobile)]
  let app = built.expect("error while building tauri application");

  // `Builder::run` is these same two calls with an empty callback.
  app.run(|_app, event| {
    // Closing the last window ends in `Exit`. Wait for a save in progress
    // before the process goes.
    #[cfg(desktop)]
    if matches!(event, tauri::RunEvent::Exit) {
      desktop::finish_writes();
    }
    #[cfg(mobile)]
    let _ = event;
  });
}

/// Point `XDG_DATA_HOME`, `XDG_CONFIG_HOME`, and `HOME` at the app's own data
/// directory, creating that directory first. On failure, returns the message
/// to answer every API call with, so the page can show it; the app keeps
/// running rather than dying before it draws anything.
///
/// Two reasons this runs first in the startup task, before the migration and
/// before the router exists:
///
/// - `set_var` writes process global state, which is only safe while nothing
///   else reads the environment. The backend resolves its data and config
///   folders from these three variables on every call, not once at startup,
///   and the readiness gate in [`api_bridge`] holds every API call until this
///   task publishes its result, so no backend call can read them first.
/// - On Android the override keeps the app in its private folder. The desktop
///   program does not call this function and uses the real folders (see
///   [`desktop`]).
#[cfg(mobile)]
fn redirect_backend_paths(app: &tauri::AppHandle) -> Result<(), String> {
  let data_dir = app
    .path()
    .app_data_dir()
    .map_err(|err| format!("The app has no data directory: {err}"))?;
  std::fs::create_dir_all(&data_dir)
    .map_err(|err| format!("The app cannot create its data directory: {err}"))?;

  std::env::set_var("XDG_DATA_HOME", &data_dir);
  std::env::set_var("XDG_CONFIG_HOME", &data_dir);
  std::env::set_var("HOME", &data_dir);
  Ok(())
}

/// Redirect the backend's paths, run the row ID migration, record the change
/// log baseline, then build the router those two clear the way for.
///
/// The order is required. Every handler that loads a synced table rejects a
/// file without row IDs, so the migration has to finish before the first
/// request, and the baseline records rows by ID, so it has to follow the
/// migration. A failed step leaves the app serving its message and touching
/// no data file.
///
/// The baseline has to run here, at the first start, not whenever it seems
/// convenient. It records what a data folder already holds, and it does that
/// once: after the phone records its own first change, adding this call would
/// come too late, and every row entered before it would stay out of the log
/// and out of every sync. On a phone that starts empty, which is how the
/// first pairing is meant to go, it records nothing and costs nothing.
#[cfg(mobile)]
fn start_backend(app: &tauri::AppHandle) -> ApiBackend {
  if let Err(message) = redirect_backend_paths(app) {
    log::error!("{message}");
    return ApiBackend::Unavailable(message);
  }

  match finguard_rs_backend::row_id_migration::migrate_row_ids() {
    Ok(report) => log::info!("{report}"),
    Err(err) => {
      log::error!("Row ID migration failed: {err}");
      return ApiBackend::Unavailable(format!(
        "The app cannot use its data: the row ID migration failed: {err}"
      ));
    }
  }

  match finguard_rs_backend::sync_baseline::baseline_change_log() {
    Ok(report) => log::info!("{report}"),
    Err(err) => {
      log::error!("Change log baseline failed: {err}");
      return ApiBackend::Unavailable(format!(
        "The app cannot use its data: recording what it already holds failed: {err}"
      ));
    }
  }

  ApiBackend::Ready(finguard_rs_backend::api::router())
}
