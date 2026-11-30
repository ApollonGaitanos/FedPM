mod backends;
mod model;
mod util;

use model::{App, Inventory, Orphan, Source};
use slint::{ModelRc, SharedString, VecModel};
use std::sync::{Arc, Mutex};
use util::human_size;

slint::include_modules!();

#[derive(Default)]
struct State {
    inv: Inventory,
    filter: String,
    source: String,
    gui_only: bool,
    /// Δείκτες στο inv.apps για τις γραμμές που φαίνονται.
    visible: Vec<usize>,
    /// Αυξάνεται σε κάθε επιλογή, για να αγνοούνται παλιά αποτελέσματα.
    detail_seq: u64,
}

type Shared = Arc<Mutex<State>>;

/// `fedpm --dump`: τυπώνει την απογραφή στο τερματικό (για debugging).
/// `fedpm --dump <όνομα>`: και τις λεπτομέρειες των εφαρμογών που ταιριάζουν.
fn dump(query: Option<String>) {
    let inv = backends::scan_all();
    for s in &inv.statuses {
        println!("[{}] {} — {}", if s.ok { "ok" } else { "!!" }, s.source.label(), s.message);
    }
    println!();
    for a in &inv.apps {
        if a.source == Source::Rpm && !a.gui {
            continue;
        }
        println!("{:<11} {:<40} {:<22} {:>10}  {}", a.source.label(), a.name, a.version, a.size.map(human_size).unwrap_or_default(), a.location);
    }
    println!("\nΟρφανά:");
    for o in &inv.orphans {
        println!("{:<11} {:<50} {:>10}  {}", o.source.label(), o.name, o.size.map(human_size).unwrap_or_default(), o.reason);
    }
    if let Some(q) = query {
        for a in inv.apps.iter().filter(|a| a.name.to_lowercase().contains(&q.to_lowercase())) {
            let b = backends::backend_for(a.source);
            println!("\n== {} ({}) ==", a.name, b.source().label());
            match b.details(a) {
                Ok(d) => println!("uses: {:?}\nused_by: {:?}\nnotes: {:?}", d.uses, d.used_by, d.notes),
                Err(e) => println!("error: {e}"),
            }
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--dump") {
        dump(args.next());
        return Ok(());
    }

    let ui = AppWindow::new()?;
    let state: Shared = Arc::new(Mutex::new(State {
        source: "all".into(),
        gui_only: true,
        ..Default::default()
    }));

    ui.on_filter_changed({
        let (w, st) = (ui.as_weak(), state.clone());
        move |text| {
            st.lock().unwrap().filter = text.to_lowercase();
            apply(&w.unwrap(), &st);
        }
    });
    ui.on_source_changed({
        let (w, st) = (ui.as_weak(), state.clone());
        move |key| {
            st.lock().unwrap().source = key.to_string();
            apply(&w.unwrap(), &st);
        }
    });
    ui.on_gui_only_changed({
        let (w, st) = (ui.as_weak(), state.clone());
        move |on| {
            st.lock().unwrap().gui_only = on;
            apply(&w.unwrap(), &st);
        }
    });
    ui.on_select({
        let (w, st) = (ui.as_weak(), state.clone());
        move |i| select(&w.unwrap(), &st, i)
    });
    ui.on_refresh({
        let (w, st) = (ui.as_weak(), state.clone());
        move || start_scan(&w.unwrap(), &st)
    });

    start_scan(&ui, &state);
    ui.run()
}

fn start_scan(ui: &AppWindow, st: &Shared) {
    ui.set_loading(true);
    ui.set_has_detail(false);
    ui.set_selected(-1);
    let (w, st) = (ui.as_weak(), st.clone());
    std::thread::spawn(move || {
        let inv = backends::scan_all();
        let _ = w.upgrade_in_event_loop(move |ui| {
            st.lock().unwrap().inv = inv;
            ui.set_loading(false);
            apply(&ui, &st);
            fill_orphans(&ui, &st);
        });
    });
}

fn passes(st: &State, a: &App) -> bool {
    if st.gui_only && a.source == Source::Rpm && !a.gui {
        return false;
    }
    st.filter.is_empty()
        || a.name.to_lowercase().contains(&st.filter)
        || a.id.to_lowercase().contains(&st.filter)
        || a.summary.to_lowercase().contains(&st.filter)
}

/// Ξαναϋπολογίζει τη λίστα σύμφωνα με φίλτρο / πηγή / «μόνο γραφικές».
fn apply(ui: &AppWindow, st: &Shared) {
    let mut s = st.lock().unwrap();

    let matching: Vec<usize> = (0..s.inv.apps.len()).filter(|&i| passes(&s, &s.inv.apps[i])).collect();

    let mut chips = vec![SourceChip {
        key: "all".into(),
        label: "Όλες".into(),
        count: matching.len() as i32,
        ok: true,
    }];
    for src in Source::ALL {
        let status = s.inv.statuses.iter().find(|x| x.source == src);
        chips.push(SourceChip {
            key: src.key().into(),
            label: src.label().into(),
            count: matching.iter().filter(|&&i| s.inv.apps[i].source == src).count() as i32,
            ok: status.map_or(true, |x| x.ok),
        });
    }

    let visible: Vec<usize> = matching
        .into_iter()
        .filter(|&i| s.source == "all" || s.inv.apps[i].source.key() == s.source)
        .collect();
    let rows: Vec<AppRow> = visible.iter().map(|&i| app_row(&s.inv.apps[i])).collect();
    s.visible = visible;

    let status = s
        .inv
        .statuses
        .iter()
        .map(|x| format!("{}: {}", x.source.label(), x.message))
        .collect::<Vec<_>>()
        .join("   ·   ");

    ui.set_chips(ModelRc::new(VecModel::from(chips)));
    ui.set_apps(ModelRc::new(VecModel::from(rows)));
    ui.set_selected(-1);
    ui.set_status_text(status.into());
}

fn fill_orphans(ui: &AppWindow, st: &Shared) {
    let s = st.lock().unwrap();
    let total: u64 = s.inv.orphans.iter().filter_map(|o| o.size).sum();
    ui.set_orphan_summary(format!("{} στοιχεία · {}", s.inv.orphans.len(), human_size(total)).into());
    let rows: Vec<OrphanRow> = s.inv.orphans.iter().map(orphan_row).collect();
    ui.set_orphans(ModelRc::new(VecModel::from(rows)));
}

fn select(ui: &AppWindow, st: &Shared, i: i32) {
    let (app, seq) = {
        let mut s = st.lock().unwrap();
        let Some(&idx) = s.visible.get(i as usize) else { return };
        s.detail_seq += 1;
        (s.inv.apps[idx].clone(), s.detail_seq)
    };

    ui.set_detail(app_row(&app));
    ui.set_has_detail(true);
    ui.set_detail_loading(true);
    ui.set_detail_uses(strings(vec![]));
    ui.set_detail_used_by(strings(vec![]));
    ui.set_detail_notes(strings(vec![]));

    let (w, st) = (ui.as_weak(), st.clone());
    std::thread::spawn(move || {
        let result = backends::backend_for(app.source).details(&app);
        let _ = w.upgrade_in_event_loop(move |ui| {
            if st.lock().unwrap().detail_seq != seq {
                return; // ο χρήστης έχει ήδη επιλέξει άλλη εφαρμογή
            }
            let d = result.unwrap_or_else(|e| model::Details {
                notes: vec![format!("Σφάλμα: {e}")],
                ..Default::default()
            });
            ui.set_detail_uses(strings(d.uses));
            ui.set_detail_used_by(strings(d.used_by));
            ui.set_detail_notes(strings(d.notes));
            ui.set_detail_loading(false);
        });
    });
}

fn strings(v: Vec<String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

fn app_row(a: &App) -> AppRow {
    AppRow {
        name: a.name.clone().into(),
        version: a.version.clone().into(),
        source: a.source.key().into(),
        source_label: a.source.label().into(),
        size: a.size.map(human_size).unwrap_or_default().into(),
        location: a.location.clone().into(),
        summary: a.summary.clone().into(),
    }
}

fn orphan_row(o: &Orphan) -> OrphanRow {
    OrphanRow {
        name: o.name.clone().into(),
        version: o.version.clone().into(),
        source: o.source.key().into(),
        source_label: o.source.label().into(),
        size: o.size.map(human_size).unwrap_or_default().into(),
        reason: o.reason.clone().into(),
    }
}
