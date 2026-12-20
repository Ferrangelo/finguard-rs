// Desktop window only: Ctrl with + (or =), with -, or with 0 zooms the page in,
// zooms it out, or resets it. The level survives a restart. See src/zoom.rs,
// which owns the steps, the limits, and the rule for a bad saved value. This
// script only maps keys to an action and keeps the saved level in localStorage.
//
// Tauri wraps this script in `(function () { ... })();`, so these declarations
// stay out of the page's global scope.

const STORAGE_KEY = "finguard-zoom-percent";

function readSaved() {
  try {
    return window.localStorage.getItem(STORAGE_KEY);
  } catch {
    return null;
  }
}

function writeSaved(percent) {
  try {
    window.localStorage.setItem(STORAGE_KEY, String(percent));
  } catch {
    // The level then lasts until the window closes.
  }
}

// One call at a time, so a fast key repeat cannot apply a stale saved value.
let queue = Promise.resolve();

function apply(action) {
  queue = queue
    .then(() => {
      const invoke = window.__TAURI_INTERNALS__ && window.__TAURI_INTERNALS__.invoke;
      return invoke("apply_zoom", { saved: readSaved(), action });
    })
    .then(writeSaved)
    .catch((err) => console.error("Zoom failed:", err));
}

// `key` covers layouts where + is not on the = key. `code` covers the number pad.
function actionFor(event) {
  if (event.key === "+" || event.key === "=" || event.code === "NumpadAdd") return "in";
  if (event.key === "-" || event.key === "_" || event.code === "NumpadSubtract") return "out";
  if (event.key === "0" || event.code === "Numpad0") return "reset";
  return null;
}

window.addEventListener(
  "keydown",
  (event) => {
    if (!event.ctrlKey || event.altKey || event.metaKey) return;
    const action = actionFor(event);
    if (action === null) return;
    event.preventDefault();
    apply(action);
  },
  true,
);

// Applies the saved level at window open. The call is asynchronous, so the
// first frame can draw at 100% for a moment before the level takes effect.
apply("keep");
