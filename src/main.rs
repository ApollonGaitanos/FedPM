mod backends;
mod model;
mod util;

use model::{App, Details, Inventory, Orphan, Source};
use slint::{ModelRc, SharedString, VecModel};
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
        ..Default::default()
    }));

    window.on_search_changed({
        let (window, state) = (window.as_weak(), state.clone());
        move |text| {
            state.lock().unwrap().search = text.to_lowercase();
            refresh_list(&window.unwrap(), &state);
        }
    });
    window.on_source_changed({
        let (window, state) = (window.as_weak(), state.clone());
        move |source| {
            state.lock().unwrap().source = source.to_string();
            refresh_list(&window.unwrap(), &state);
        }
    });
    window.on_graphical_only_changed({
        let (window, state) = (window.as_weak(), state.clone());
        move |enabled| {
            state.lock().unwrap().graphical_only = enabled;
            refresh_list(&window.unwrap(), &state);
        }
    });
    window.on_app_selected({
        let (window, state) = (window.as_weak(), state.clone());
        move |row| show_details(&window.unwrap(), &state, row)
    });
    window.on_rescan({
        let (window, state) = (window.as_weak(), state.clone());
        move || start_scan(&window.unwrap(), &state)
    });

    start_scan(&window, &state);
    window.run()
}

/// Scans the system on a background thread and fills the UI when done.
fn start_scan(window: &AppWindow, state: &SharedState) {
    window.set_scanning(true);
    window.set_has_details(false);
    window.set_selected_row(-1);

    let (window, state) = (window.as_weak(), state.clone());
    std::thread::spawn(move || {
        let inventory = backends::scan_all();
        let _ = window.upgrade_in_event_loop(move |window| {
            state.lock().unwrap().inventory = inventory;
            window.set_scanning(false);
            refresh_list(&window, &state);
            refresh_orphans(&window, &state);
        });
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
    window.set_orphans(ModelRc::new(VecModel::from(
        orphans.iter().map(orphan_row).collect::<Vec<_>>(),
    )));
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

    let (window, state) = (window.as_weak(), state.clone());
    std::thread::spawn(move || {
        let result = backends::backend_for(app.source).details(&app);
        let _ = window.upgrade_in_event_loop(move |window| {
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
        });
    });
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

fn orphan_row(orphan: &Orphan) -> OrphanRow {
    OrphanRow {
        name: orphan.name.clone().into(),
        version: orphan.version.clone().into(),
        source: orphan.source.key().into(),
        source_label: orphan.source.label().into(),
        size: size_text(orphan.size),
        reason: orphan.reason.clone().into(),
        risk: orphan.risk.clone().unwrap_or_default().into(),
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
