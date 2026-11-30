mod actions;
mod backends;
mod elf;
mod model;
mod usage;
mod util;

use actions::HistoryEntry;
use model::{App, Details, Inventory, Orphan, Source, Target};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::sync::{Arc, Mutex};
use util::human_size;

slint::include_modules!();

/// UI state shared between callbacks and background threads.
#[derive(Default)]
struct State {
    inventory: Inventory,
    search: String,
    source: String,
    graphical_only: bool,
    /// Indexes into `inventory.apps` for the rows currently shown.
    shown: Vec<usize>,
    /// Bumped on every selection so late results for an old selection are dropped.
    selection: u64,
    /// One flag per entry of `inventory.orphans`.
    orphan_checked: Vec<bool>,
    /// What the open confirmation dialog would remove.
    pending: Vec<Target>,
    history: Vec<HistoryEntry>,
}

type SharedState = Arc<Mutex<State>>;

fn main() -> Result<(), slint::PlatformError> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--dump") {
        print_inventory(args.next());
        return Ok(());
    }

    let window = AppWindow::new()?;
    let state: SharedState = Arc::new(Mutex::new(State {
        source: "all".into(),
        graphical_only: true,
        history: actions::load_history(),
        ..Default::default()
    }));

    // Apps page
    window.on_search_changed(with(
        &window,
        &state,
        |window, state, text: SharedString| {
            state.lock().unwrap().search = text.to_lowercase();
            refresh_list(&window, &state);
        },
    ));
    window.on_source_changed(with(
        &window,
        &state,
        |window, state, source: SharedString| {
            state.lock().unwrap().source = source.to_string();
            refresh_list(&window, &state);
        },
    ));
    window.on_graphical_only_changed(with(&window, &state, |window, state, enabled: bool| {
        state.lock().unwrap().graphical_only = enabled;
        refresh_list(&window, &state);
    }));
    window.on_app_selected(with(&window, &state, |window, state, row: i32| {
        show_details(&window, &state, row)
    }));
    window.on_rescan(with0(&window, &state, |window, state| {
        start_scan(&window, &state)
    }));

    // Orphans page
    window.on_orphan_toggled(with(&window, &state, |window, state, row: i32| {
        if let Some(flag) = state.lock().unwrap().orphan_checked.get_mut(row as usize) {
            *flag = !*flag;
        }
        refresh_orphans(&window, &state);
    }));
    window.on_select_safe_orphans(with0(&window, &state, |window, state| {
        {
            let mut state = state.lock().unwrap();
            let safe: Vec<bool> = state
                .inventory
                .orphans
                .iter()
                .map(|o| o.risk.is_none() && o.target.is_some())
                .collect();
            state.orphan_checked = safe;
        }
        refresh_orphans(&window, &state);
    }));
    window.on_clear_orphan_selection(with0(&window, &state, |window, state| {
        state
            .lock()
            .unwrap()
            .orphan_checked
            .iter_mut()
            .for_each(|f| *f = false);
        refresh_orphans(&window, &state);
    }));
    window.on_remove_selected(with0(&window, &state, |window, state| {
        preview_removal(&window, &state)
    }));
    window.on_confirm_dialog(with0(&window, &state, |window, state| {
        confirm_removal(&window, &state)
    }));
    window.on_close_dialog(with0(&window, &state, |window, _state| {
        window.set_dialog_open(false)
    }));

    // History page
    window.on_undo(with(&window, &state, |window, state, row: i32| {
        undo(&window, &state, row)
    }));

    refresh_history(&window, &state);
    start_scan(&window, &state);
    window.run()
}

/// Builds a callback that receives the window and the shared state.
fn with<A>(
    window: &AppWindow,
    state: &SharedState,
    f: impl Fn(AppWindow, SharedState, A) + 'static,
) -> impl Fn(A) + 'static {
    let (weak, state) = (window.as_weak(), state.clone());
    move |arg| {
        if let Some(window) = weak.upgrade() {
            f(window, state.clone(), arg)
        }
    }
}

/// Same as [`with`], for callbacks without arguments.
fn with0(
    window: &AppWindow,
    state: &SharedState,
    f: impl Fn(AppWindow, SharedState) + 'static,
) -> impl Fn() + 'static {
    let call = with(window, state, move |window, state, ()| f(window, state));
    move || call(())
}

/// Runs `work` on a background thread, then `done` on the UI thread.
fn in_background<T: Send + 'static>(
    window: &AppWindow,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(AppWindow, T) + Send + 'static,
) {
    let weak: Weak<AppWindow> = window.as_weak();
    std::thread::spawn(move || {
        let result = work();
        let _ = weak.upgrade_in_event_loop(move |window| done(window, result));
    });
}

/// Scans the system on a background thread and fills the UI when done.
fn start_scan(window: &AppWindow, state: &SharedState) {
    window.set_scanning(true);
    window.set_has_details(false);
    window.set_selected_row(-1);
    let state = state.clone();
    in_background(window, backends::scan_all, move |window, inventory| {
        {
            let mut state = state.lock().unwrap();
            state.orphan_checked = vec![false; inventory.orphans.len()];
            state.inventory = inventory;
        }
        window.set_scanning(false);
        refresh_list(&window, &state);
        refresh_orphans(&window, &state);
    });
}

fn matches_filters(state: &State, app: &App) -> bool {
    if state.graphical_only && app.source == Source::Rpm && !app.gui {
        return false;
    }
    let search = &state.search;
    search.is_empty()
        || app.name.to_lowercase().contains(search)
        || app.id.to_lowercase().contains(search)
        || app.summary.to_lowercase().contains(search)
}

/// Rebuilds the app list and the per-source counters from the current filters.
fn refresh_list(window: &AppWindow, state: &SharedState) {
    let mut state = state.lock().unwrap();
    let apps = &state.inventory.apps;

    let matching: Vec<usize> = (0..apps.len())
        .filter(|&i| matches_filters(&state, &apps[i]))
        .collect();

    let mut chips = vec![SourceChip {
        key: "all".into(),
        label: "All".into(),
        count: matching.len() as i32,
        available: true,
    }];
    chips.extend(Source::ALL.iter().map(|&source| {
        SourceChip {
            key: source.key().into(),
            label: source.label().into(),
            count: matching
                .iter()
                .filter(|&&i| apps[i].source == source)
                .count() as i32,
            available: state
                .inventory
                .statuses
                .iter()
                .find(|s| s.source == source)
                .map_or(true, |s| s.ok),
        }
    }));

    let shown: Vec<usize> = matching
        .into_iter()
        .filter(|&i| state.source == "all" || apps[i].source.key() == state.source)
        .collect();
    let rows: Vec<AppRow> = shown.iter().map(|&i| app_row(&apps[i])).collect();

    let status = state
        .inventory
        .statuses
        .iter()
        .map(|s| format!("{}: {}", s.source.label(), s.message))
        .collect::<Vec<_>>()
        .join("   ·   ");

    state.shown = shown;
    window.set_chips(ModelRc::new(VecModel::from(chips)));
    window.set_apps(ModelRc::new(VecModel::from(rows)));
    window.set_selected_row(-1);
    window.set_status_line(status.into());
}

fn refresh_orphans(window: &AppWindow, state: &SharedState) {
    let state = state.lock().unwrap();
    let orphans = &state.inventory.orphans;
    let total: u64 = orphans.iter().filter_map(|o| o.size).sum();
    let to_review = orphans.iter().filter(|o| o.risk.is_some()).count();
    window.set_orphan_summary(
        format!(
            "{} items · {} · {} to review",
            orphans.len(),
            human_size(total),
            to_review
        )
        .into(),
    );
    let rows: Vec<OrphanRow> = orphans
        .iter()
        .zip(&state.orphan_checked)
        .map(|(orphan, &checked)| orphan_row(orphan, checked))
        .collect();
    window.set_selected_orphans(state.orphan_checked.iter().filter(|&&c| c).count() as i32);
    window.set_orphans(ModelRc::new(VecModel::from(rows)));
}

fn refresh_history(window: &AppWindow, state: &SharedState) {
    let state = state.lock().unwrap();
    let rows: Vec<HistoryRow> = state.history.iter().map(history_row).collect();
    window.set_history(ModelRc::new(VecModel::from(rows)));
}

fn open_dialog(window: &AppWindow, title: &str, message: &str) {
    window.set_dialog_title(title.into());
    window.set_dialog_message(message.into());
    window.set_dialog_lines(string_model(Vec::new()));
    window.set_dialog_warnings(string_model(Vec::new()));
    window.set_dialog_can_confirm(false);
    window.set_dialog_busy(true);
    window.set_dialog_open(true);
}

fn finish_dialog(window: &AppWindow, message: String, lines: Vec<String>, warnings: Vec<String>) {
    window.set_dialog_message(message.into());
    window.set_dialog_lines(string_model(lines));
    window.set_dialog_warnings(string_model(warnings));
    window.set_dialog_busy(false);
}

/// Shows exactly what will go before anything is touched.
fn preview_removal(window: &AppWindow, state: &SharedState) {
    let targets: Vec<Target> = {
        let mut state = state.lock().unwrap();
        let targets: Vec<Target> = state
            .inventory
            .orphans
            .iter()
            .zip(&state.orphan_checked)
            .filter(|(_, &checked)| checked)
            .filter_map(|(orphan, _)| orphan.target.clone())
            .collect();
        state.pending = targets.clone();
        targets
    };
    if targets.is_empty() {
        return;
    }

    open_dialog(
        window,
        "Remove selected items",
        "Checking what will be removed…",
    );
    window.set_dialog_confirm_label("Remove".into());
    in_background(
        window,
        move || actions::preview(&targets),
        |window, result| match result {
            Ok(preview) => {
                let message = format!(
                    "{} item(s) will be removed. You can undo this later from History.",
                    preview.lines.len()
                );
                finish_dialog(&window, message, preview.lines, preview.warnings);
                window.set_dialog_can_confirm(true);
            }
            Err(e) => finish_dialog(
                &window,
                "Nothing was removed.".into(),
                Vec::new(),
                vec![e.to_string()],
            ),
        },
    );
}

fn confirm_removal(window: &AppWindow, state: &SharedState) {
    let targets = std::mem::take(&mut state.lock().unwrap().pending);
    open_dialog(
        window,
        "Removing…",
        "Your system may ask for your password.",
    );
    let state = state.clone();
    in_background(
        window,
        move || actions::remove(&targets),
        move |window, entry| {
            let message = if entry.problems.is_empty() {
                format!(
                    "Removed {} item(s). Undo is available in History.",
                    entry.removed.len()
                )
            } else if entry.removed.is_empty() {
                "Nothing was removed.".to_string()
            } else {
                format!("Removed {} item(s), with problems:", entry.removed.len())
            };
            finish_dialog(
                &window,
                message,
                entry.removed.clone(),
                entry.problems.clone(),
            );
            window.set_dialog_title("Done".into());
            if !entry.removed.is_empty() {
                let mut locked = state.lock().unwrap();
                locked.history.insert(0, entry);
                let _ = actions::save_history(&locked.history);
                drop(locked);
                refresh_history(&window, &state);
                start_scan(&window, &state);
            }
        },
    );
}

fn undo(window: &AppWindow, state: &SharedState, row: i32) {
    let Some(entry) = state.lock().unwrap().history.get(row as usize).cloned() else {
        return;
    };
    open_dialog(window, "Undoing…", "Your system may ask for your password.");
    let state = state.clone();
    in_background(
        window,
        move || actions::undo(&entry),
        move |window, result| {
            window.set_dialog_title("Done".into());
            match result {
                Ok(()) => {
                    finish_dialog(
                        &window,
                        "Everything was restored.".into(),
                        Vec::new(),
                        Vec::new(),
                    );
                    let mut locked = state.lock().unwrap();
                    if let Some(entry) = locked.history.get_mut(row as usize) {
                        entry.undone = true;
                    }
                    let _ = actions::save_history(&locked.history);
                    drop(locked);
                    refresh_history(&window, &state);
                    start_scan(&window, &state);
                }
                Err(e) => finish_dialog(
                    &window,
                    "Some things could not be restored.".into(),
                    Vec::new(),
                    vec![e.to_string()],
                ),
            }
        },
    );
}

/// Shows the selected app right away, then loads its dependencies in the background.
fn show_details(window: &AppWindow, state: &SharedState, row: i32) {
    let (app, selection) = {
        let mut state = state.lock().unwrap();
        let Some(&index) = state.shown.get(row as usize) else {
            return;
        };
        state.selection += 1;
        (state.inventory.apps[index].clone(), state.selection)
    };

    window.set_details_app(app_row(&app));
    window.set_has_details(true);
    window.set_details_loading(true);
    set_details(window, Details::default());

    let state = state.clone();
    in_background(
        window,
        move || backends::backend_for(app.source).details(&app),
        move |window, result| {
            if state.lock().unwrap().selection != selection {
                return; // the user has already picked another app
            }
            set_details(
                &window,
                result.unwrap_or_else(|e| Details {
                    notes: vec![format!("Error: {e}")],
                    ..Default::default()
                }),
            );
            window.set_details_loading(false);
        },
    );
}

fn set_details(window: &AppWindow, details: Details) {
    window.set_details_uses(string_model(details.uses));
    window.set_details_used_by(string_model(details.used_by));
    window.set_details_notes(string_model(details.notes));
}

fn string_model(items: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(
        items
            .into_iter()
            .map(SharedString::from)
            .collect::<Vec<_>>(),
    ))
}

fn size_text(size: Option<u64>) -> SharedString {
    size.map(human_size).unwrap_or_default().into()
}

fn app_row(app: &App) -> AppRow {
    AppRow {
        name: app.name.clone().into(),
        version: app.version.clone().into(),
        source: app.source.key().into(),
        source_label: app.source.label().into(),
        size: size_text(app.size),
        location: app.location.clone().into(),
        summary: app.summary.clone().into(),
    }
}

fn orphan_row(orphan: &Orphan, checked: bool) -> OrphanRow {
    OrphanRow {
        name: orphan.name.clone().into(),
        version: orphan.version.clone().into(),
        source: orphan.source.key().into(),
        source_label: orphan.source.label().into(),
        size: size_text(orphan.size),
        reason: orphan.reason.clone().into(),
        risk: orphan.risk.clone().unwrap_or_default().into(),
        last_used: orphan.last_used.clone().unwrap_or_default().into(),
        checked,
        removable: orphan.target.is_some(),
    }
}

fn history_row(entry: &HistoryEntry) -> HistoryRow {
    let when = usage::format_timestamp(entry.when);
    let count = entry.removed.len();
    HistoryRow {
        title: format!("Removed {count} item{}", if count == 1 { "" } else { "s" }).into(),
        when: when.into(),
        items: entry.removed.join(", ").into(),
        problems: entry.problems.join(" ").into(),
        can_undo: !entry.undone && !entry.undo.is_empty(),
        undone: entry.undone,
    }
}

/// `fedpm --dump [name]`: prints the inventory, plus details for apps matching `name`.
fn print_inventory(query: Option<String>) {
    let inventory = backends::scan_all();
    for status in &inventory.statuses {
        let mark = if status.ok { "ok" } else { "!!" };
        println!("[{mark}] {} — {}", status.source.label(), status.message);
    }

    println!("\nApps (RPM: graphical only):");
    for app in inventory
        .apps
        .iter()
        .filter(|a| a.source != Source::Rpm || a.gui)
    {
        let size = app.size.map(human_size).unwrap_or_default();
        println!(
            "  {:<9} {:<36} {:<20} {:>9}  {}",
            app.source.label(),
            app.name,
            app.version,
            size,
            app.location
        );
    }

    println!("\nOrphans:");
    for orphan in &inventory.orphans {
        let size = orphan.size.map(human_size).unwrap_or_default();
        println!(
            "  {:<9} {:<44} {:>9}  {}",
            orphan.source.label(),
            orphan.name,
            size,
            orphan.reason
        );
        if let Some(last_used) = &orphan.last_used {
            println!("  {:<9} · {last_used}", "");
        }
        if let Some(risk) = &orphan.risk {
            println!("  {:<9} ⚠ {risk}", "");
        }
    }

    let Some(query) = query.map(|q| q.to_lowercase()) else {
        return;
    };
    for app in inventory
        .apps
        .iter()
        .filter(|a| a.name.to_lowercase().contains(&query))
    {
        println!("\n== {} ({}) ==", app.name, app.source.label());
        match backends::backend_for(app.source).details(app) {
            Ok(d) => println!(
                "uses:    {}\nused by: {}\nnotes:   {}",
                d.uses.join(", "),
                d.used_by.join(", "),
                d.notes.join(" | ")
            ),
            Err(e) => println!("error: {e}"),
        }
    }
}
