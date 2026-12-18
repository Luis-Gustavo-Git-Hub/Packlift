use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use fs2::FileExt;
use packlift::{
    appimage_download::{direct_appimage_source, download_direct, resolve_direct, DirectDownload},
    core::{PackliftError, Result},
    flatpak::{self, UpdateGroup},
    installer::{
        directory_file_bytes, managed_appimage_path_for_record, normalize_appimage_source,
        recover_appimage_stage,
    },
    system::{home_dir, host_access_available, operation, packlift_data_dir, LogHandler, Runner},
};

use crate::{home_label, i18n::tr, operations_ui, text_button};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    System,
    Flatpaks,
    AppImages,
}

#[derive(Clone, Copy)]
enum SystemUpdater {
    RpmOstree,
    PackageKit,
}

#[derive(Clone)]
enum Backend {
    System(SystemUpdater),
    Flatpaks(Vec<UpdateGroup>),
    AppImages(String, Vec<AppImageUpdate>),
}

#[derive(Clone)]
struct AppImageUpdate {
    item: operations_ui::UpdateItem,
    id: String,
    path: std::path::PathBuf,
    source: Option<String>,
    download: Option<DirectDownload>,
}

impl AppImageUpdate {
    fn command(&self, updater: &str, mode: &str) -> Vec<String> {
        let mut args = command(&[updater, mode]);
        if let Some(source) = &self.source {
            args.push(format!("--update-info={source}"));
        }
        args.extend(["--".into(), self.path.to_string_lossy().into_owned()]);
        args
    }
}

struct Available {
    backend: Backend,
    available: bool,
    reboot_required: bool,
    packages: Vec<String>,
    runtime_updates: usize,
    failed_remotes: Vec<String>,
    unsupported: usize,
    supported: usize,
}

type CheckResult = std::result::Result<Available, String>;

#[derive(Default)]
struct CheckState {
    cached: Option<(Instant, Rc<CheckResult>, String)>,
    waiting: Vec<std::rc::Weak<Section>>,
    invalidated: bool,
}

fn invalidate_check(source: Source) {
    CHECKS.with_borrow_mut(|checks| {
        if let Some(state) = checks.get_mut(&source) {
            state.cached = None;
            state.invalidated = !state.waiting.is_empty();
        }
    });
}

pub(super) fn appimage_settings(
    window: &adw::ApplicationWindow,
    record: &serde_json::Value,
    saved: impl Fn(serde_json::Value) + 'static,
) -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let Some(id) = record["id"].as_str().map(str::to_owned) else {
        return panel;
    };
    let Some(path) = managed_appimage_path_for_record(&packlift_data_dir(), record) else {
        return panel;
    };
    let options = adw::PreferencesGroup::new();
    let source = adw::EntryRow::builder()
        .title(tr("AppImage update source"))
        .build();
    let stored = record["appimage_update_source"]
        .as_str()
        .unwrap_or_default();
    source.set_text(stored.strip_prefix("zsync|").unwrap_or(stored));
    options.add(&source);
    panel.append(&options);
    panel.append(&home_label(
        tr("Use an HTTPS .zsync link, an HTTPS or FTP .AppImage link, or a release source. Leave blank to use the AppImage’s own source."),
        "dim-label",
    ));
    let formats = adw::ExpanderRow::builder()
        .title(tr("Release source formats"))
        .build();
    let example = home_label(
        "github|https://github.com/owner/project|*-x86_64.AppImage\ngitlab|https://gitlab.com/group/project|*-x86_64.AppImage\ncodeberg|https://codeberg.org/owner/project|*-x86_64.AppImage\nforgejo|https://forge.example.org/owner/project|*-x86_64.AppImage",
        "dim-label",
    );
    example.set_selectable(true);
    example.set_margin_start(12);
    example.set_margin_end(12);
    example.set_margin_top(8);
    example.set_margin_bottom(8);
    formats.add_row(&example);
    options.add(&formats);
    let status = home_label("", "dim-label");
    status.set_visible(false);
    panel.append(&status);

    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let save = text_button(tr("Save"));
    let folder = text_button(tr("Show AppImage in folder"));
    actions.append(&save);
    actions.append(&folder);
    panel.append(&actions);
    let parent = window.downgrade();
    let folder_path = path.clone();
    folder.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let parent = window.downgrade();
        gtk::FileLauncher::new(Some(&gio::File::for_path(&folder_path))).open_containing_folder(
            Some(&window),
            gio::Cancellable::NONE,
            move |result| {
                if let (Err(error), Some(window)) = (result, parent.upgrade()) {
                    crate::show_error(&window, &error.to_string());
                }
            },
        );
    });
    let history = adw::PreferencesGroup::new();
    history.set_title(tr("Previous AppImage versions"));
    {
        let refresh: Rc<Box<dyn Fn()>> = Rc::new_cyclic(
            |refresh: &std::rc::Weak<Box<dyn Fn()>>| {
                let history = history.downgrade();
                let app = window.application().map(|app| app.downgrade());
                let rows = RefCell::new(Vec::<adw::ActionRow>::new());
                let id = id.clone();
                let refresh = refresh.clone();
                Box::new(move || {
                    let Some(history) = history.upgrade() else {
                        return;
                    };
                    for row in rows.borrow_mut().drain(..) {
                        history.remove(&row);
                    }
                    let held = path.with_file_name("hold-appimage-version").exists();
                    history.set_description(held.then(|| tr("Automatic updates are paused for this AppImage until you update it manually.")));
                    match appimage_versions(&path) {
                        Ok(versions) if !versions.is_empty() => {
                            for version in versions {
                                let date = i64::try_from(version)
                                    .ok()
                                    .and_then(|time| glib::DateTime::from_unix_local(time).ok())
                                    .and_then(|date| date.format("%x %X").ok())
                                    .map_or_else(|| version.to_string(), |date| date.to_string());
                                let row_title = read_appimage_history(&path, version)
                                    .and_then(|entry| entry.version)
                                    .map_or_else(
                                        || date.clone(),
                                        |version| format!("{version} · {date}"),
                                    );
                                let row = adw::ActionRow::builder()
                                    .use_markup(false)
                                    .title(row_title)
                                    .build();
                                let restore = text_button(tr("Restore"));
                                restore.set_valign(gtk::Align::Center);
                                let (app, id, refresh) = (app.clone(), id.clone(), refresh.clone());
                                restore.connect_clicked(move |button| {
                                    let Some(app) = app.as_ref().and_then(glib::WeakRef::upgrade)
                                    else {
                                        return;
                                    };
                                    let title =
                                        format!("{} · {id}", tr("Restoring an AppImage version"));
                                    if operations_ui::has_active_title(&title) {
                                        return;
                                    }
                                    button.set_sensitive(false);
                                    let button = button.downgrade();
                                    let id = id.clone();
                                    let refresh = refresh.clone();
                                    operations_ui::submit(
                                        &app,
                                        &title,
                                        move |log| {
                                            restore_appimage(&id, version, log).map(|_| None)
                                        },
                                        move |result| {
                                            if result.is_ok() {
                                                invalidate_check(Source::AppImages);
                                                if let Some(refresh) = refresh.upgrade() {
                                                    refresh();
                                                }
                                            }
                                        },
                                        move || {
                                            if let Some(button) = button.upgrade() {
                                                button.set_sensitive(true);
                                            }
                                        },
                                    );
                                });
                                row.add_suffix(&restore);
                                history.add(&row);
                                rows.borrow_mut().push(row);
                            }
                        }
                        result => {
                            let title = if result.is_err() {
                                tr("Could not read AppImage history.")
                            } else {
                                tr("No previous versions saved.")
                            };
                            let row = adw::ActionRow::builder().title(title).build();
                            history.add(&row);
                            rows.borrow_mut().push(row);
                        }
                    }
                })
            },
        );
        history.connect_map(move |_| refresh());
    }
    panel.append(&history);
    let source = source.downgrade();
    let status = status.downgrade();
    let saved = Rc::new(saved);
    let application = window.application().map(|app| app.downgrade());
    save.connect_clicked(move |button| {
        let (Some(source), Some(status)) = (source.upgrade(), status.upgrade()) else {
            return;
        };
        let input = source.text().to_string();
        button.set_sensitive(false);
        source.set_sensitive(false);
        status.set_visible(false);
        let (button, source, status) = (button.downgrade(), source.downgrade(), status.downgrade());
        let (id, saved) = (id.clone(), saved.clone());
        let hold = application
            .as_ref()
            .and_then(glib::WeakRef::upgrade)
            .map(|app| app.hold());
        glib::MainContext::default().spawn_local(async move {
            let _hold = hold;
            let result = gio::spawn_blocking(move || {
                crate::installer()?.set_appimage_update_source(&id, &input)
            })
            .await
            .unwrap_or_else(|_| {
                Err(PackliftError::Message(
                    tr("The operation ended unexpectedly.").into(),
                ))
            });
            if let Some(button) = button.upgrade() {
                button.set_sensitive(true);
            }
            if let Some(source) = source.upgrade() {
                source.set_sensitive(true);
            }
            let message = match result {
                Ok(record) => {
                    invalidate_check(Source::AppImages);
                    saved(record);
                    tr("Update source saved.").to_owned()
                }
                Err(error) => match error.to_string().as_str() {
                    "Use an HTTPS .zsync link, an HTTPS or FTP .AppImage link, or a supported release source." => {
                        tr("Use an HTTPS .zsync link, an HTTPS or FTP .AppImage link, or a supported release source.")
                            .into()
                    }
                    message => message.to_owned(),
                },
            };
            if let Some(status) = status.upgrade() {
                status.set_text(&message);
                status.set_visible(true);
            }
        });
    });
    panel
}

fn command(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

fn system_command(args: &[&str]) -> Vec<String> {
    ["env", "LC_ALL=C.UTF-8"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

const UPDATE_INTERVAL_DAYS: [u64; 4] = [0, 1, 7, 30];

thread_local! {
    static AUTO_UPDATE_TIMER_STARTED: Cell<bool> = const { Cell::new(false) };
    static AUTO_CHECK_TIMER_STARTED: Cell<bool> = const { Cell::new(false) };
    static BACKGROUND_MODE_STARTED: Cell<bool> = const { Cell::new(false) };
    static BACKGROUND_CHECK_RUNNING: Cell<bool> = const { Cell::new(false) };
    static AUTO_RETRY: RefCell<BTreeMap<Source, Instant>> = const { RefCell::new(BTreeMap::new()) };
    static CHECKS: RefCell<BTreeMap<Source, CheckState>> = const { RefCell::new(BTreeMap::new()) };
    static UPDATE_SECTIONS: RefCell<Vec<std::rc::Weak<Section>>> = const { RefCell::new(Vec::new()) };
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn automatic_updates_can_use_network() -> bool {
    let network = gio::NetworkMonitor::default();
    network.is_network_available() && !network.is_network_metered()
}

fn running_on_battery() -> bool {
    let Ok(supplies) = fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    let mut has_battery = false;
    let mut has_external_power = false;
    let mut external_power_connected = false;
    for supply in supplies.flatten() {
        let path = supply.path();
        let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim().eq_ignore_ascii_case("battery") {
            has_battery = true;
        } else if fs::read_to_string(path.join("online")).is_ok_and(|online| online.trim() == "1") {
            has_external_power = true;
            external_power_connected = true;
        } else if path.join("online").exists() {
            has_external_power = true;
        }
    }
    has_battery && has_external_power && !external_power_connected
}

fn schedule_path() -> std::path::PathBuf {
    packlift_data_dir().join("updates.json")
}

fn autostart_path() -> std::path::PathBuf {
    home_dir()
        .join(".config")
        .join("autostart")
        .join("io.github.luis_gustavo_git_hub.Packlift-background.desktop")
}

fn autostart_disabled_marker() -> std::path::PathBuf {
    home_dir()
        .join(".config")
        .join("packlift")
        .join("disable-autostart")
}

fn start_with_system_enabled() -> bool {
    !autostart_disabled_marker().exists()
}

fn set_start_with_system(enabled: bool) {
    let marker = autostart_disabled_marker();
    if let Some(parent) = marker.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    if enabled {
        let _ = fs::remove_file(marker);
    } else if fs::write(marker, "disabled").is_err() {
        return;
    }
    write_autostart_entry(enabled);
}

fn write_autostart_entry(enabled: bool) {
    let path = autostart_path();
    if !enabled {
        let _ = fs::remove_file(path);
        return;
    }
    let Some(parent) = path.parent() else { return };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let (exec, try_exec) = if std::path::Path::new("/.flatpak-info").is_file() {
        (
            "flatpak run --command=packlift io.github.luis_gustavo_git_hub.Packlift --background-updates",
            "flatpak",
        )
    } else {
        ("packlift --background-updates", "packlift")
    };
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Packlift background updates\nComment=Check and install updates in the background\nExec={exec}\nTryExec={try_exec}\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n"
    );
    let temporary = path.with_extension("desktop.tmp");
    if fs::write(&temporary, entry).is_ok() {
        let _ = fs::rename(temporary, path);
    }
}

pub(super) fn ensure_background_autostart() {
    let enabled = start_with_system_enabled();
    write_autostart_entry(enabled);
}

fn background_check_due(source: Source, state: &serde_json::Value, now: u64) -> bool {
    let (days, last) = schedule_from_state(source, state);
    let checked = state[check_key(source)].as_u64().unwrap_or(0);
    // A due installation already performs its own check.
    days > 0
        && !schedule_is_due(source, days, last, now)
        && (checked == 0 || checked > now || now - checked >= 30 * 60)
}

fn start_background_checks() {
    if !automatic_updates_can_use_network()
        || running_on_battery()
        || operations_ui::active_count() > 0
        || BACKGROUND_CHECK_RUNNING.with(Cell::get)
    {
        return;
    }
    let state = update_state();
    let now = now_epoch();
    let sources = [Source::System, Source::Flatpaks, Source::AppImages]
        .into_iter()
        .filter(|&source| {
            (source == Source::AppImages || host_access_available())
                && background_check_due(source, &state, now)
        })
        .collect::<Vec<_>>();
    if sources.is_empty() {
        return;
    }
    BACKGROUND_CHECK_RUNNING.with(|running| running.set(true));
    glib::MainContext::default().spawn_local(async move {
        for source in sources {
            if !automatic_updates_can_use_network() || operations_ui::active_count() > 0 {
                break;
            }
            crate::tray::set_update_status(source, tr("Checking for updates…"));
            let status = match gio::spawn_blocking(move || check(source)).await {
                Ok(Ok(result)) if result.failed_remotes.is_empty() => {
                    record_last_check(source, now_epoch());
                    if result.reboot_required {
                        tr("System restart required")
                    } else if result.available {
                        tr("Updates available")
                    } else {
                        tr("Up to date")
                    }
                }
                _ => tr("Could not check for updates. See the Packlift log."),
            };
            crate::tray::set_update_status(source, status);
        }
        BACKGROUND_CHECK_RUNNING.with(|running| running.set(false));
    });
}

pub(super) fn run_background(app: &adw::Application) {
    if BACKGROUND_MODE_STARTED.with(|started| started.replace(true)) {
        return;
    }
    // Keep the headless GTK application alive for its scheduled checks.
    std::mem::forget(app.hold());
    crate::tray::start();
    migrate_schedule();
    let app = app.upcast_ref::<gtk::Application>().downgrade();
    if let Some(app) = app.upgrade() {
        schedule_due_updates(&app);
        start_background_checks();
    }
    glib::timeout_add_seconds_local(60, move || {
        let Some(app) = app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        schedule_due_updates(&app);
        glib::ControlFlow::Continue
    });
    glib::timeout_add_seconds_local(5 * 60, || {
        start_background_checks();
        glib::ControlFlow::Continue
    });
}

impl Source {
    fn schedule_keys(self) -> (&'static str, &'static str) {
        match self {
            Self::System => ("system_interval_days", "system_last_auto_update"),
            Self::Flatpaks => ("flatpak_interval_days", "flatpak_last_installed_update"),
            Self::AppImages => ("interval_days", "last_auto_update"),
        }
    }

    pub(super) fn manual_title(self) -> &'static str {
        match self {
            Source::System => tr("Updating system"),
            Source::Flatpaks => tr("Updating Flatpaks"),
            Source::AppImages => tr("Updating AppImages"),
        }
    }

    pub(super) fn auto_title(self) -> &'static str {
        match self {
            Self::System => tr("Automatic system updates"),
            Self::Flatpaks => tr("Automatic Flatpak updates"),
            Self::AppImages => tr("Automatic AppImage updates"),
        }
    }
}

fn read_schedule(source: Source) -> (u64, u64) {
    schedule_from_state(source, &update_state())
}

fn schedule_from_state(source: Source, state: &serde_json::Value) -> (u64, u64) {
    let (interval, last) = source.schedule_keys();
    let days = state[interval]
        .as_u64()
        .or_else(|| {
            (source != Source::System)
                .then(|| state["interval_days"].as_u64())
                .flatten()
        })
        .filter(|days| UPDATE_INTERVAL_DAYS.contains(days))
        .unwrap_or(1);
    let last_run = state[last].as_u64().unwrap_or(0);
    (days, last_run)
}

// Keep the previous shared frequency, but only successful Flatpak
// installations count toward the new interval.
fn migrate_schedule() {
    let (interval, _) = Source::Flatpaks.schedule_keys();
    edit_update_state(|state| {
        if state[interval].is_null() {
            let (days, _) = schedule_from_state(Source::Flatpaks, state);
            state[interval] = serde_json::json!(days);
        }
    });
}

fn update_state() -> serde_json::Value {
    read_update_state(&schedule_path())
}

fn read_update_state(path: &std::path::Path) -> serde_json::Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}

fn edit_update_state(edit: impl FnOnce(&mut serde_json::Value)) {
    let _ = edit_update_state_file(&schedule_path(), edit);
}

fn edit_update_state_file(
    path: &std::path::Path,
    edit: impl FnOnce(&mut serde_json::Value),
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    FileExt::lock_exclusive(&lock)?;
    let previous = read_update_state(path);
    let mut state = previous.clone();
    edit(&mut state);
    if state == previous {
        return Ok(());
    }
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, state.to_string())?;
    fs::rename(temporary, path)
}

fn set_update_interval(source: Source, days: u64) {
    edit_update_state(|state| {
        let (interval, last) = source.schedule_keys();
        let (previous, _) = schedule_from_state(source, state);
        state[interval] = serde_json::json!(days);
        if previous == 0 && days > 0 {
            state[last] = serde_json::json!(0);
        }
        if source == Source::Flatpaks {
            state["flatpak_last_attempt"] = serde_json::Value::Null;
        }
    });
}

fn mark_update_installed(source: Source) {
    edit_update_state(|state| state[source.schedule_keys().1] = serde_json::json!(now_epoch()));
}

fn check_key(source: Source) -> &'static str {
    match source {
        Source::System => "last_checked_system",
        Source::Flatpaks => "last_checked_flatpaks",
        Source::AppImages => "last_checked_appimages",
    }
}

fn last_check_time(source: Source) -> String {
    let timestamp = update_state()[check_key(source)].as_i64();
    let formatted = format_update_time(timestamp);
    formatted.map_or_else(
        || tr("Not checked yet").to_owned(),
        |time| tr("Last checked: {time}").replace("{time}", &time),
    )
}

fn format_update_time(timestamp: Option<i64>) -> Option<String> {
    timestamp
        .filter(|timestamp| *timestamp > 0)
        .and_then(|timestamp| glib::DateTime::from_unix_local(timestamp).ok())
        .and_then(|date| date.format("%x %H:%M").ok())
        .map(|date| date.to_string())
}

fn record_last_check(source: Source, timestamp: u64) -> String {
    edit_update_state(|state| state[check_key(source)] = serde_json::json!(timestamp));
    last_check_time(source)
}

fn format_flatpak_status(result: &Available) -> String {
    let apps = result.packages.len();
    match (apps, result.runtime_updates) {
        (1, 0) => tr("1 app needs updates").to_owned(),
        (count, 0) => tr("{count} apps need updates").replace("{count}", &count.to_string()),
        (0, 1) => tr("1 runtime update available").to_owned(),
        (0, runtimes) => {
            tr("{count} runtime updates available").replace("{count}", &runtimes.to_string())
        }
        (count, runtimes) => tr("{count} apps and {runtimes} runtime updates available")
            .replace("{count}", &count.to_string())
            .replace("{runtimes}", &runtimes.to_string()),
    }
}

fn should_show_update_button(source: Source, available: bool, reboot_required: bool) -> bool {
    available || (source == Source::System && reboot_required)
}

fn system_updater(runner: &Runner) -> Option<SystemUpdater> {
    let rpm_ostree = runner.available("rpm-ostree");
    if rpm_ostree
        && runner
            .run(
                &command(&["test", "-e", "/run/ostree-booted"]),
                false,
                true,
                false,
            )
            .is_ok_and(|output| output.status.success())
    {
        Some(SystemUpdater::RpmOstree)
    } else if runner.available("pkcon") {
        Some(SystemUpdater::PackageKit)
    } else if rpm_ostree {
        Some(SystemUpdater::RpmOstree)
    } else {
        None
    }
}

fn check_system(runner: &Runner) -> Result<Available> {
    let Some(updater) = system_updater(runner) else {
        return Err(PackliftError::Message(
            tr("System update support is unavailable for this distribution.").into(),
        ));
    };
    runner.write("Checking for system updates");
    let output = match updater {
        SystemUpdater::RpmOstree => runner.capture(
            &system_command(&[
                "sh",
                "-c",
                "rpm-ostree upgrade --check; result=$?; if test \"$result\" -eq 77; then printf '%s\\n' 'No updates available'; exit 0; fi; exit \"$result\"",
            ]),
            false,
        )?,
        SystemUpdater::PackageKit => {
            runner.run(
                &system_command(&["pkcon", "--noninteractive", "refresh", "force"]),
                false,
                true,
                true,
            )?;
            runner.capture(
                &system_command(&[
                    "sh",
                    "-c",
                    "output=$(pkcon --noninteractive get-updates); result=$?; printf '%s\\n' \"$output\"; if test \"$result\" -eq 5; then case \"$output\" in *'There are no updates available at this time.'*) exit 0;; esac; fi; exit \"$result\"",
                ]),
                false,
            )?
        }
    };
    let available = match updater {
        SystemUpdater::RpmOstree => {
            let output = output.to_ascii_lowercase();
            if output.contains("no upgrade available") || output.contains("no updates available") {
                false
            } else if output.contains("automatic updates are not enabled") {
                return Err(PackliftError::Message(
                    tr("rpm-ostree cannot check updates until an update policy is enabled.").into(),
                ));
            } else if !output.trim().is_empty() {
                true
            } else {
                return Err(PackliftError::Message(
                    tr("Could not read the system update check result. See the Packlift log.")
                        .into(),
                ));
            }
        }
        SystemUpdater::PackageKit => {
            let output = output.to_ascii_lowercase();
            !output.contains("no updates available")
                && output.lines().map(str::trim).any(|line| {
                    !line.is_empty()
                        && !line.starts_with("getting updates")
                        && !line.starts_with("finished")
                        && !line.starts_with("status:")
                        && !line.starts_with("percentage:")
                        && !line.starts_with("refreshing")
                        && !line.starts_with("loading")
                })
        }
    };
    let reboot_required = match updater {
        SystemUpdater::RpmOstree => runner
            .capture(&system_command(&["rpm-ostree", "status", "--json"]), false)
            .is_ok_and(|status| rpm_ostree_has_staged_deployment(&status)),
        SystemUpdater::PackageKit => packagekit_reboot_required(runner),
    };
    Ok(Available {
        backend: Backend::System(updater),
        available,
        reboot_required,
        packages: if available {
            vec![tr("System update").to_owned()]
        } else {
            Vec::new()
        },
        runtime_updates: 0,
        failed_remotes: Vec::new(),
        unsupported: 0,
        supported: 1,
    })
}

fn rpm_ostree_has_staged_deployment(status: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(status)
        .ok()
        .and_then(|status| status["deployments"].as_array().cloned())
        .is_some_and(|deployments| {
            deployments
                .iter()
                .any(|deployment| deployment["staged"].as_bool() == Some(true))
        })
}

fn packagekit_reboot_required(runner: &Runner) -> bool {
    if runner
        .run(
            &system_command(&["test", "-e", "/run/reboot-required"]),
            false,
            true,
            false,
        )
        .is_ok_and(|output| output.status.success())
    {
        return true;
    }
    runner.available("needs-restarting")
        && runner
            .run(
                &system_command(&["needs-restarting", "-r"]),
                false,
                true,
                false,
            )
            .is_ok_and(|output| output.status.code() == Some(1))
}

fn register_update_sections(sections: &[Rc<Section>]) {
    UPDATE_SECTIONS.with_borrow_mut(|registered| {
        registered.retain(|section| section.strong_count() > 0);
        registered.extend(sections.iter().map(Rc::downgrade));
    });
}

fn ensure_auto_check_timer() {
    if AUTO_CHECK_TIMER_STARTED.with(|started| started.replace(true)) {
        return;
    }
    let mut last_refresh = Instant::now();
    let mut flatpak_finished = update_state()["flatpak_last_attempt_finished"].as_u64();
    glib::timeout_add_seconds_local(60, move || {
        let finished = update_state()["flatpak_last_attempt_finished"].as_u64();
        if finished != flatpak_finished {
            flatpak_finished = finished;
            invalidate_check(Source::Flatpaks);
            refresh_visible_sections();
        }
        if last_refresh.elapsed() >= Duration::from_secs(30 * 60) {
            last_refresh = Instant::now();
            refresh_visible_sections();
        }
        glib::ControlFlow::Continue
    });
}

fn refresh_visible_sections() {
    let sections = UPDATE_SECTIONS.with_borrow_mut(|registered| {
        let sections = registered
            .iter()
            .filter_map(std::rc::Weak::upgrade)
            .collect::<Vec<_>>();
        registered.retain(|section| section.strong_count() > 0);
        sections
    });
    for section in sections {
        if section.status.root().is_some() {
            section.refresh();
        }
    }
}

pub(super) fn distribution_icon(size: i32) -> gtk::Image {
    let image = gtk::Image::from_icon_name("computer-symbolic");
    image.set_pixel_size(size);
    let weak = image.downgrade();
    glib::MainContext::default().spawn_local(async move {
        if let Ok((name, icon)) = gio::spawn_blocking(distribution_identity).await {
            if let Some(image) = weak.upgrade() {
                image.set_tooltip_text(Some(&name));
                let theme = gtk::IconTheme::for_display(&image.display());
                if let Some(icon) = [icon.as_str(), "distributor-logo", "computer-symbolic"]
                    .into_iter()
                    .find(|icon| theme.has_icon(icon))
                {
                    image.set_icon_name(Some(icon));
                }
            }
        }
    });
    image
}

fn distribution_identity() -> (String, String) {
    let result = Runner::new(None, Arc::new(|_| {}))
        .and_then(|runner| runner.capture(&command(&["cat", "/etc/os-release"]), false));
    let Ok(contents) = result else {
        return (
            tr("Linux distribution").to_owned(),
            "computer-symbolic".to_owned(),
        );
    };
    let values: BTreeMap<_, _> = contents
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key, value.trim_matches('"')))
        .collect();
    let name = values
        .get("PRETTY_NAME")
        .copied()
        .unwrap_or("Linux distribution")
        .to_owned();
    let candidate = values
        .get("LOGO")
        .map(|logo| (*logo).to_owned())
        .or_else(|| values.get("ID").map(|id| format!("distributor-logo-{id}")))
        .unwrap_or_else(|| "computer-symbolic".to_owned());
    (name, candidate)
}

const FLATPAK_RETRY_SECONDS: u64 = 15 * 60;

fn flatpak_schedule_is_due(state: &serde_json::Value, now: u64) -> bool {
    let (days, last_run) = schedule_from_state(Source::Flatpaks, state);
    let last_attempt = state["flatpak_last_attempt"].as_u64().unwrap_or(0);
    schedule_is_due(Source::Flatpaks, days, last_run, now)
        && (last_attempt == 0 || last_attempt > now || now - last_attempt >= FLATPAK_RETRY_SECONDS)
}

fn apply_automatic_flatpaks(log: LogHandler) -> Result<()> {
    let source = Source::Flatpaks;
    let _operation = operation(&packlift_data_dir())?;
    // Both the window and login process can submit a job. Only the one
    // that acquires the lock and still has a due schedule will check.
    let started = now_epoch();
    if !flatpak_schedule_is_due(&update_state(), started) {
        return Ok(());
    }
    edit_update_state(|state| state["flatpak_last_attempt"] = serde_json::json!(started));
    let result = (|| -> Result<()> {
        let runner = Runner::new(None, log)?;
        runner.write("Checking Flatpak updates");
        let pending = flatpak::pending_updates(&runner);
        record_last_check(source, now_epoch());
        let pending = pending?;
        install_flatpaks(&runner, &pending.groups, true)?;
        if !pending.failed_remotes.is_empty() {
            return Err(PackliftError::Message(pending.failed_remotes.join("\n")));
        }
        if !pending.groups.is_empty() {
            let remaining = flatpak::pending_updates(&runner)?;
            if !remaining.failed_remotes.is_empty() {
                return Err(PackliftError::Message(remaining.failed_remotes.join("\n")));
            }
            if !remaining.groups.is_empty() {
                return Err(PackliftError::Message(
                    tr("Some Flatpak updates are still pending.").into(),
                ));
            }
            mark_update_installed(source);
        }
        Ok(())
    })();
    edit_update_state(|state| {
        state["flatpak_auto_error"] =
            serde_json::json!(result.as_ref().err().map(|error| error.to_string()));
        state["flatpak_last_attempt_finished"] = serde_json::json!(now_epoch());
    });
    result
}

fn update_system(log: LogHandler, noninteractive: bool) -> Result<bool> {
    let _operation = operation(&packlift_data_dir())?;
    let no_update_available = Arc::new(AtomicBool::new(false));
    let observed_no_update = no_update_available.clone();
    let log: LogHandler = Arc::new(move |line| {
        if rpm_ostree_reports_no_upgrade(line) {
            observed_no_update.store(true, Ordering::Relaxed);
        }
        log(line);
    });
    let runner = Runner::new(None, log)?;
    let available = check_system(&runner)?;
    record_last_check(Source::System, now_epoch());
    if available.available {
        if let Backend::System(updater) = available.backend {
            install_system_update(&runner, updater, noninteractive)?;
        }
    }
    Ok(available.available && !no_update_available.load(Ordering::Relaxed))
}

fn rpm_ostree_reports_no_upgrade(line: &str) -> bool {
    line.trim().eq_ignore_ascii_case("No upgrade available.")
        || line.trim().eq_ignore_ascii_case("No upgrade available")
}

fn apply_due_update(source: Source, log: LogHandler, background: bool) -> Result<()> {
    if background {
        return operations_ui::publish_background_update(source, log, |log| {
            apply_due_update(source, log, false)
        });
    }
    match source {
        Source::System => {
            update_system(log, true)?;
        }
        Source::Flatpaks => apply_automatic_flatpaks(log)?,
        Source::AppImages => {
            let runner = Runner::new(None, log.clone())?;
            let available = check_appimages(&runner)?;
            record_last_check(source, now_epoch());
            if available.available {
                apply_with_mode(&available.backend, log, true)?;
            }
            if !available.failed_remotes.is_empty() {
                return Err(PackliftError::Message(available.failed_remotes.join("\n")));
            }
        }
    }
    Ok(())
}

fn schedule_is_due(source: Source, days: u64, last_run: u64, now: u64) -> bool {
    let schedule_jitter = match source {
        Source::System => 131,
        Source::Flatpaks => 0,
        Source::AppImages => 419,
    };
    days > 0
        && (last_run == 0
            || last_run > now
            || now - last_run
                >= days * 24 * 60 * 60
                    + if schedule_jitter == 0 {
                        0
                    } else {
                        schedule_jitter + last_run % 127
                    })
}

fn schedule_due_updates(app: &gtk::Application) {
    let now = now_epoch();
    if !automatic_updates_can_use_network() {
        return;
    }
    let battery = running_on_battery();
    for source in [Source::Flatpaks, Source::System, Source::AppImages] {
        if operations_ui::background_running(source) || (battery && source != Source::Flatpaks) {
            continue;
        }
        if source == Source::System
            && (BACKGROUND_CHECK_RUNNING.with(Cell::get)
                || operations_ui::has_active_title(tr("Updating system")))
        {
            continue;
        }
        if matches!(source, Source::System | Source::Flatpaks) && !host_access_available() {
            continue;
        }
        let state = update_state();
        let (days, last_run) = schedule_from_state(source, &state);
        let due = if source == Source::Flatpaks {
            flatpak_schedule_is_due(&state, now)
        } else {
            schedule_is_due(source, days, last_run, now)
        };
        if !due {
            continue;
        }
        let title = source.auto_title();
        if operations_ui::has_active_title(title)
            || (source == Source::Flatpaks
                && operations_ui::has_active_title(tr("Updating Flatpaks")))
            || (source == Source::AppImages
                && operations_ui::has_active_title(tr("Updating AppImages")))
        {
            continue;
        }
        let retry = if source != Source::System {
            FLATPAK_RETRY_SECONDS
        } else {
            60 * 60
        };
        let retry_later = AUTO_RETRY.with_borrow(|attempts| {
            attempts
                .get(&source)
                .is_some_and(|last| last.elapsed() < Duration::from_secs(retry))
        });
        if retry_later {
            continue;
        }
        AUTO_RETRY.with_borrow_mut(|attempts| attempts.insert(source, Instant::now()));
        let background = BACKGROUND_MODE_STARTED.with(Cell::get);
        operations_ui::submit(
            app,
            title,
            move |log| apply_due_update(source, log, background).map(|_| None),
            move |result| {
                if background {
                    crate::tray::set_update_status(
                        source,
                        if result.is_ok() {
                            tr("Completed")
                        } else {
                            tr("Failed")
                        },
                    );
                }
                if source != Source::Flatpaks && result.is_ok() {
                    mark_update_installed(source);
                }
                invalidate_check(source);
                refresh_visible_sections();
            },
            || {},
        );
    }
}

fn ensure_auto_update_timer(app: &gtk::Application) {
    if AUTO_UPDATE_TIMER_STARTED.with(|started| started.replace(true)) {
        return;
    }
    let start = app.downgrade();
    glib::MainContext::default().spawn_local(async move {
        let _ = gio::spawn_blocking(migrate_schedule).await;
        if let Some(app) = start.upgrade() {
            schedule_due_updates(&app);
        }
    });
    let app = app.downgrade();
    glib::timeout_add_seconds_local(60, move || {
        let Some(app) = app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        schedule_due_updates(&app);
        glib::ControlFlow::Continue
    });
}

fn check(source: Source) -> Result<Available> {
    let runner = Runner::new(None, Arc::new(|_| {}))?;
    match source {
        Source::System => check_system(&runner),
        Source::Flatpaks => check_all_flatpaks(&runner),
        Source::AppImages => check_appimages(&runner),
    }
}

fn appimage_updater(runner: &Runner) -> Option<(&'static str, bool)> {
    if runner.sandbox {
        return std::path::Path::new("/app/bin/appimageupdate")
            .is_file()
            .then_some(("/app/bin/appimageupdate", true));
    }
    if runner.available("appimageupdate") {
        Some(("appimageupdate", false))
    } else if runner.available("appimageupdatetool") {
        Some(("appimageupdatetool", false))
    } else {
        None
    }
}

fn active_release_tag(record: &serde_json::Value) -> Option<&str> {
    let applied = &record["appimage_direct_version"];
    applied["source"]
        .as_str()
        .filter(|source| !source.starts_with("https://"))?;
    applied["version"].as_str()
}

fn direct_version_matches(record: &serde_json::Value, source: &str, version: &str) -> bool {
    let applied = &record["appimage_direct_version"];
    applied["source"].as_str() == Some(source) && applied["version"].as_str() == Some(version)
}

fn check_appimages(runner: &Runner) -> Result<Available> {
    use packlift::system::Registry;
    runner.write("Checking AppImage updates");
    let updater = appimage_updater(runner);
    let data = packlift_data_dir();
    let registry = Registry::new(&data)?;
    let mut updates = Vec::new();
    let mut names = Vec::new();
    let mut failed = Vec::new();
    let mut unsupported = 0;
    let mut supported = 0;

    for app in registry.apps()? {
        if app["method"] != "local" {
            continue;
        }
        let Some(id) = app["id"].as_str() else {
            continue;
        };
        let Some(path) = managed_appimage_path_for_record(&data, &app) else {
            continue;
        };
        if !path.is_file() {
            let sandbox_only = app["sandbox_only"].as_bool() == Some(true);
            let migrated = sandbox_only
                && app["source"]
                    .as_str()
                    .map(std::path::Path::new)
                    .filter(|source| {
                        source.is_file()
                            && source
                                .extension()
                                .is_some_and(|ext| ext.eq_ignore_ascii_case("appimage"))
                    })
                    .is_some_and(|source| fs::copy(source, &path).is_ok());
            if !migrated {
                unsupported += if sandbox_only { 1 } else { 0 };
                continue;
            }
        }
        let name = app["name"].as_str().unwrap_or("AppImage");
        let item = operations_ui::UpdateItem {
            reference: format!("appimage/{id}"),
            name: name.to_owned(),
            icon: app["exports"][0]["icon"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            previous: active_release_tag(&app)
                .map(str::to_owned)
                .or_else(|| extracted_appimage_version(&path.with_file_name("payload")))
                .or_else(|| app["version"].as_str().map(str::to_owned))
                .unwrap_or_default(),
            ..Default::default()
        };
        let source = match normalize_appimage_source(
            app["appimage_update_source"].as_str().unwrap_or_default(),
        ) {
            Ok(source) => source,
            Err(error) => {
                failed.push(format!("{name}: {error}"));
                continue;
            }
        };
        if let Some(source) = source
            .as_deref()
            .filter(|source| direct_appimage_source(source))
        {
            supported += 1;
            match resolve_direct(runner, source) {
                Ok(download) if !direct_version_matches(&app, source, &download.version) => {
                    names.push(name.to_owned());
                    let mut item = item;
                    if source.contains('|') {
                        item.target.clone_from(&download.version);
                        item.notes.clone_from(&download.notes);
                    }
                    updates.push(AppImageUpdate {
                        item,
                        id: id.to_owned(),
                        path,
                        source: Some(source.to_owned()),
                        download: Some(download),
                    });
                }
                Ok(_) => {}
                Err(error) => failed.push(format!("{name}: {error}")),
            }
            continue;
        }
        let Some((updater, local)) = updater else {
            unsupported += 1;
            continue;
        };
        if source.is_some() && updater == "appimageupdatetool" {
            failed.push(format!(
                "{name}: {}",
                tr("This updater cannot use a custom AppImage source.")
            ));
            continue;
        }
        let target = AppImageUpdate {
            item,
            id: id.to_owned(),
            path,
            source,
            download: None,
        };
        if target.source.is_none() {
            let describe = runner.capture(&target.command(updater, "--describe"), local);
            if !describe.is_ok_and(|output| {
                output.lines().any(|line| {
                    line.trim_start()
                        .strip_prefix("Update info:")
                        .is_some_and(|info| !info.trim().is_empty())
                })
            }) {
                unsupported += 1;
                continue;
            }
        }
        supported += 1;
        let result = match runner.run(
            &target.command(updater, "--check-for-update"),
            local,
            true,
            false,
        ) {
            Ok(result) => result,
            Err(error) => {
                failed.push(format!("{name}: {error}"));
                continue;
            }
        };
        let diagnostic = String::from_utf8_lossy(&result.stderr);
        if diagnostic.contains("Error:") {
            failed.push(format!(
                "{}: {}",
                app["name"].as_str().unwrap_or("AppImage"),
                diagnostic.trim()
            ));
            continue;
        }
        match result.status.code() {
            Some(0) => {}
            Some(1) => {
                updates.push(target);
                names.push(app["name"].as_str().unwrap_or("AppImage").to_owned());
            }
            _ => {
                let detail = diagnostic.lines().last().unwrap_or("").trim().to_owned();
                failed.push(if detail.is_empty() {
                    app["name"].as_str().unwrap_or("AppImage").to_owned()
                } else {
                    format!("{}: {detail}", app["name"].as_str().unwrap_or("AppImage"))
                });
            }
        }
    }

    Ok(Available {
        backend: Backend::AppImages(
            updater.map_or_else(String::new, |(name, _)| name.to_owned()),
            updates,
        ),
        available: !names.is_empty(),
        reboot_required: false,
        packages: names,
        runtime_updates: 0,
        failed_remotes: failed,
        unsupported,
        supported,
    })
}

fn flatpak_items(groups: &[UpdateGroup]) -> Vec<operations_ui::UpdateItem> {
    let mut items = Vec::new();
    for group in groups {
        for reference in &group.refs {
            let change = group.versions.get(reference).cloned().unwrap_or_default();
            items.push(operations_ui::UpdateItem {
                reference: reference.clone(),
                name: if change.name.is_empty() {
                    crate::flatpak_app_name(reference)
                } else {
                    change.name
                },
                previous: change.previous,
                target: change.target,
                origin: group.origin.clone(),
                scope: group.scope.into(),
                ..Default::default()
            });
        }
    }
    items
}

fn install_flatpaks(runner: &Runner, groups: &[UpdateGroup], noninteractive: bool) -> Result<()> {
    let mut items = flatpak_items(groups);
    operations_ui::report_items(items.clone());
    let result = flatpak::install_updates(runner, groups, noninteractive);
    for scope in ["--user", "--system"] {
        if !groups.iter().any(|group| group.scope == scope) {
            continue;
        }
        let Ok(list) = runner.capture(
            &command(&[
                "flatpak",
                "list",
                scope,
                "--columns=ref,active:full,version,options",
            ]),
            false,
        ) else {
            continue;
        };
        for item in items.iter_mut().filter(|item| item.scope == scope) {
            let Some(change) = groups
                .iter()
                .filter(|group| group.scope == scope)
                .find_map(|group| group.versions.get(&item.reference))
            else {
                continue;
            };
            item.applied = flatpak::target_installed(&list, &item.reference, change);
        }
    }
    operations_ui::report_items(items);
    result
}

fn check_all_flatpaks(runner: &Runner) -> Result<Available> {
    let pending = flatpak::pending_updates(runner)?;
    let mut packages = BTreeSet::new();
    let mut runtime_updates = 0;
    for group in &pending.groups {
        for reference in &group.refs {
            if let Some(id) = reference
                .strip_prefix("app/")
                .and_then(|app| app.split('/').next())
            {
                packages.insert(id.to_owned());
            } else if reference.starts_with("runtime/") {
                runtime_updates += 1;
            }
        }
    }
    Ok(Available {
        available: !pending.groups.is_empty(),
        reboot_required: false,
        backend: Backend::Flatpaks(pending.groups),
        packages: packages.into_iter().collect(),
        runtime_updates,
        failed_remotes: pending.failed_remotes,
        unsupported: 0,
        supported: 0,
    })
}

fn install_system_update(
    runner: &Runner,
    updater: SystemUpdater,
    noninteractive: bool,
) -> Result<()> {
    let args = match updater {
        SystemUpdater::RpmOstree => {
            runner.write("Staging the system update");
            if runner.available("script") {
                // rpm-ostree hides live download metrics when stdout is a pipe.
                let args = system_command(&[
                    "TERM=xterm",
                    "script",
                    "-qefc",
                    "stty cols 180 rows 24; exec rpm-ostree upgrade",
                    "/dev/null",
                ]);
                runner.run_with_terminal_progress(&args)?;
                return Ok(());
            }
            system_command(&["rpm-ostree", "upgrade"])
        }
        SystemUpdater::PackageKit => {
            runner.write("Installing system updates");
            if noninteractive {
                system_command(&["pkcon", "--noninteractive", "update-system"])
            } else {
                system_command(&["pkcon", "update-system"])
            }
        }
    };
    runner.run(&args, false, true, true)?;
    Ok(())
}

fn apply(backend: &Backend, log: LogHandler) -> Result<()> {
    apply_with_mode(backend, log, false)
}

fn apply_with_mode(backend: &Backend, log: LogHandler, noninteractive: bool) -> Result<()> {
    let _operation = operation(&packlift_data_dir())?;
    let runner = Runner::new(None, log)?;
    match backend {
        Backend::System(updater) => install_system_update(&runner, *updater, noninteractive)?,
        Backend::Flatpaks(groups) => install_flatpaks(&runner, groups, noninteractive)?,
        Backend::AppImages(updater, paths) => {
            let registry = packlift::system::Registry::new(&runner.data)?;
            let records = registry.apps()?;
            let mut deferred = false;
            for target in paths {
                let current = records
                    .iter()
                    .find(|app| app["id"].as_str() == Some(&target.id) && app["method"] == "local");
                let Some(app) = current else {
                    continue;
                };
                let source = normalize_appimage_source(
                    app["appimage_update_source"].as_str().unwrap_or_default(),
                )?;
                if source != target.source
                    || !target.path.is_file()
                    || (noninteractive
                        && target.path.with_file_name("hold-appimage-version").exists())
                {
                    continue;
                }
                if target.download.as_ref().is_some_and(|download| {
                    target.source.as_deref().is_some_and(|source| {
                        direct_version_matches(app, source, &download.version)
                    })
                }) {
                    continue;
                }
                let host_app = app["sandbox_only"] != true;
                if appimage_in_use(&runner, &target.path, host_app)? {
                    if noninteractive {
                        deferred = true;
                        runner.write("Skipping a running AppImage");
                        continue;
                    }
                    return Err(close_running_appimage());
                }
                operations_ui::report_items(vec![target.item.clone()]);
                runner.write("Applying AppImage update");
                let applied = replace_appimage(
                    &runner,
                    &target.path,
                    host_app,
                    (
                        app["appimage_direct_version"]["source"]
                            .as_str()
                            .or(target.source.as_deref()),
                        active_release_tag(app),
                    ),
                    |staged| {
                        if let (Some(download), Some(source)) =
                            (&target.download, target.source.as_deref())
                        {
                            download_direct(&runner, download, staged)?;
                            let (kind, arch) = packlift::core::detect(staged)?;
                            let (_, previous_arch) = packlift::core::detect(&target.path)?;
                            if kind != "appimage" || arch != previous_arch {
                                return Err(PackliftError::Message(
                                    tr("The download is not an AppImage for the same architecture.").into(),
                                ));
                            }
                            if resolve_direct(&runner, source)? != *download {
                                return Err(PackliftError::Message(
                                    tr("The AppImage source changed during download. Check for updates again.").into(),
                                ));
                            }
                            return Ok(());
                        }
                        fs::copy(&target.path, staged)?;
                        let target = AppImageUpdate {
                            path: staged.to_owned(),
                            ..target.clone()
                        };
                        runner.run(
                            &target.command(updater, "--overwrite"),
                            runner.sandbox,
                            true,
                            true,
                        )?;
                        Ok(())
                    },
                )?;
                if applied {
                    let mut item = target.item.clone();
                    item.applied = true;
                    if item.target.is_empty() {
                        item.target =
                            extracted_appimage_version(&target.path.with_file_name("payload"))
                                .unwrap_or_default();
                    }
                    let mut record = app.clone();
                    if !item.target.is_empty() {
                        record["version"] = serde_json::json!(item.target);
                    }
                    operations_ui::report_items(vec![item]);
                    record["appimage_icon_quality_version"] = serde_json::Value::Null;
                    record["appimage_direct_version"] = target.download.as_ref().map_or(
                        serde_json::Value::Null,
                        |download| serde_json::json!({"source": target.source, "version": download.version}),
                    );
                    registry.save(&record)?;
                    clear_appimage_hold(&target.path)?;
                } else if noninteractive {
                    deferred = true;
                    runner.write("Skipping an AppImage opened during the update");
                } else {
                    return Err(close_running_appimage());
                }
            }
            if deferred {
                return Err(close_running_appimage());
            }
        }
    }
    Ok(())
}

fn close_running_appimage() -> PackliftError {
    PackliftError::Message(tr("Close the AppImage before updating or restoring it.").into())
}

// The sandbox's /proc cannot see host-launched AppImages. Query the host
// when it owns the process, and propagate a failed check instead of updating.
fn appimage_in_use(runner: &Runner, image: &std::path::Path, host_app: bool) -> Result<bool> {
    if !runner.sandbox || !host_app {
        return Ok(appimage_running(image));
    }
    let image = image.canonicalize()?;
    let payload = image.with_file_name("payload");
    let output = runner.capture(
        &command(&[
            "bash",
            "-c",
            HOST_APPIMAGE_PROCESS_CHECK,
            "packlift",
            &image.to_string_lossy(),
            &payload.to_string_lossy(),
        ]),
        false,
    )?;
    Ok(output.trim() == "running")
}

const HOST_APPIMAGE_PROCESS_CHECK: &str = r#"
image=$1
payload=$2
matches() {
    [[ $1 == "$image" || $1 == "$image (deleted)" || $1 == "$payload" || $1 == "$payload/"* ]]
}
for proc in /proc/[0-9]*; do
    if [[ -O "$proc" ]]; then
        exe=$(readlink -- "$proc/exe" 2>/dev/null)
        if matches "$exe"; then printf running; exit 0; fi
        if [[ -r "$proc/environ" ]]; then
            while IFS= read -r -d '' entry; do
                case "$entry" in
                    APPDIR=*|APPIMAGE=*)
                        if matches "${entry#*=}"; then printf running; exit 0; fi ;;
                esac
            done 2>/dev/null < "$proc/environ"
        fi
    fi
done
printf stopped
"#;

fn appimage_running(image: &std::path::Path) -> bool {
    let image = image.canonicalize().unwrap_or_else(|_| image.to_owned());
    let payload = image.with_file_name("payload");
    let Ok(processes) = fs::read_dir("/proc") else {
        return false;
    };
    processes
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        })
        .any(|entry| {
            let base = entry.path();
            let matches = |path: &std::path::Path| path == image || path.starts_with(&payload);
            if fs::read_link(base.join("exe")).is_ok_and(|exe| matches(&exe)) {
                return true;
            }
            fs::read(base.join("environ")).is_ok_and(|environment| {
                environment.split(|byte| *byte == 0).any(|pair| {
                    [b"APPDIR=".as_slice(), b"APPIMAGE=".as_slice()]
                        .iter()
                        .any(|key| {
                            pair.strip_prefix(*key).is_some_and(|value| {
                                use std::os::unix::ffi::OsStrExt;
                                matches(std::path::Path::new(std::ffi::OsStr::from_bytes(value)))
                            })
                        })
                })
            })
        })
}

const APPIMAGE_HISTORY_LIMIT: usize = 3;

fn clear_appimage_hold(image: &std::path::Path) -> std::io::Result<()> {
    match fs::remove_file(image.with_file_name("hold-appimage-version")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn restore_appimage(id: &str, version: u64, log: LogHandler) -> Result<()> {
    let data = packlift_data_dir();
    let _operation = operation(&data)?;
    let runner = Runner::new(Some(data.clone()), log)?;
    let registry = packlift::system::Registry::new(&data)?;
    let mut record = registry
        .apps()?
        .into_iter()
        .find(|app| app["id"].as_str() == Some(id) && app["method"] == "local")
        .ok_or_else(|| {
            PackliftError::Message(tr("This AppImage is no longer in the library.").into())
        })?;
    let path = managed_appimage_path_for_record(&data, &record)
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            PackliftError::Message(tr("This AppImage is no longer in the library.").into())
        })?;
    let host_app = record["sandbox_only"] != true;
    if appimage_in_use(&runner, &path, host_app)? {
        return Err(close_running_appimage());
    }
    if !appimage_versions(&path)?.contains(&version) {
        return Err(PackliftError::Message(
            tr("This AppImage version is no longer available.").into(),
        ));
    }
    let source = path
        .with_file_name("versions")
        .join(format!("{version}.AppImage"));
    if let Some(entry) = read_appimage_history(&path, version) {
        if packlift::system::sha256(&source)? != entry.sha256 {
            return Err(PackliftError::Message(
                tr("The saved AppImage failed its integrity check.").into(),
            ));
        }
    }
    let current_source = record["appimage_direct_version"]["source"]
        .as_str()
        .or(record["appimage_update_source"].as_str());
    let hold = path.with_file_name("hold-appimage-version");
    let already_held = hold.exists();
    fs::write(&hold, [])?;
    let result = replace_appimage(
        &runner,
        &path,
        host_app,
        (current_source, active_release_tag(&record)),
        |stage| {
            fs::copy(source, stage)?;
            Ok(())
        },
    )
    .and_then(|was_restored| {
        if was_restored {
            Ok(())
        } else {
            Err(close_running_appimage())
        }
    });
    if result.is_ok() && !record["appimage_direct_version"].is_null() {
        record["appimage_direct_version"] = serde_json::Value::Null;
        registry.save(&record)?;
    }
    if result.is_err() && !already_held {
        let _ = clear_appimage_hold(&path);
    }
    result
}

fn appimage_versions(image: &std::path::Path) -> std::io::Result<Vec<u64>> {
    let history = image.with_file_name("versions");
    let entries = match fs::read_dir(history) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if let Some(id) = name
            .strip_suffix(".AppImage")
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|id| name == format!("{id}.AppImage"))
        {
            versions.push(id);
        }
    }
    versions.sort_unstable_by(|a, b| b.cmp(a));
    Ok(versions)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AppImageHistory {
    version: Option<String>,
    source: Option<String>,
    sha256: String,
}

fn appimage_history_file(image: &std::path::Path, id: u64) -> std::path::PathBuf {
    image.with_file_name("versions").join(format!("{id}.json"))
}

fn read_appimage_history(image: &std::path::Path, id: u64) -> Option<AppImageHistory> {
    let file = fs::File::open(appimage_history_file(image, id)).ok()?;
    use std::io::Read;
    serde_json::from_reader(file.take(16 * 1024)).ok()
}

fn extracted_appimage_version(payload: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let canonical = payload.canonicalize().ok()?;
    for directory in [payload.to_owned(), payload.join("usr/share/applications")] {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten().take(128) {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "desktop") {
                continue;
            }
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if !path.starts_with(&canonical) || !path.is_file() {
                continue;
            }
            let Ok(file) = fs::File::open(path) else {
                continue;
            };
            let mut content = String::new();
            if file.take(64 * 1024).read_to_string(&mut content).is_err() {
                continue;
            }
            if let Some(version) = content
                .lines()
                .find_map(|line| line.strip_prefix("X-AppImage-Version="))
                .map(str::trim)
                .filter(|version| {
                    !version.is_empty()
                        && version.len() <= 120
                        && !version.contains(char::is_control)
                })
            {
                return Some(version.to_owned());
            }
        }
    }
    None
}

fn current_appimage_history(
    image: &std::path::Path,
    source: Option<&str>,
) -> Result<AppImageHistory> {
    Ok(AppImageHistory {
        version: extracted_appimage_version(&image.with_file_name("payload")),
        source: source.map(str::to_owned),
        sha256: packlift::system::sha256(image)?,
    })
}

fn replace_appimage(
    runner: &Runner,
    image: &std::path::Path,
    host_app: bool,
    (source, version): (Option<&str>, Option<&str>),
    prepare: impl FnOnce(&std::path::Path) -> Result<()>,
) -> Result<bool> {
    recover_appimage_stage(image)?;
    let payload = image.with_file_name("payload");
    let payload_bytes = if payload.is_dir() {
        directory_file_bytes(&payload)?
    } else {
        0
    };
    let required = fs::metadata(image)?
        .len()
        .saturating_mul(2)
        .saturating_add(payload_bytes);
    if fs2::available_space(image)? < required {
        return Err(PackliftError::Message(
            tr("There is not enough free space to update this AppImage.").into(),
        ));
    }
    let stage = image.with_file_name(".packlift-update");
    fs::create_dir(&stage)?;
    let staged = stage.join("program.AppImage");
    let result = (|| {
        prepare(&staged)?;
        let extract = packlift::installer::appimage_offset(image)?.is_some();
        unpack_updated_appimage(runner, &staged, &stage, extract)?;
        let mut history = current_appimage_history(image, source)?;
        if history.version.is_none() {
            history.version = version.map(str::to_owned);
        }
        if appimage_in_use(runner, image, host_app)? {
            return Ok(false);
        }
        commit_appimage(image, &staged, &stage, &history)?;
        Ok(true)
    })();
    // If an exceptional recovery failure left the original payload here,
    // preserve it so it can still be recovered.
    if !stage.join("previous-payload").exists() || result.is_ok() {
        let _ = fs::remove_dir_all(&stage);
    }
    result
}

fn archive_appimage(
    image: &std::path::Path,
    archive: &std::path::Path,
    temporary: &std::path::Path,
    link: impl FnOnce(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if let Err(error) = link(image, archive) {
        if archive.exists() {
            return Err(error);
        }
        fs::copy(image, temporary)?;
        fs::rename(temporary, archive)?;
    }
    Ok(())
}

fn commit_appimage(
    image: &std::path::Path,
    staged: &std::path::Path,
    stage: &std::path::Path,
    entry: &AppImageHistory,
) -> Result<()> {
    let history = image.with_file_name("versions");
    fs::create_dir_all(&history)?;
    let versions = appimage_versions(image)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let version = now.max(versions.first().map_or(0, |id| id.saturating_add(1)));
    let archive = history.join(format!("{version}.AppImage"));
    let metadata = appimage_history_file(image, version);
    let staged_metadata = stage.join("history.json");
    fs::write(&staged_metadata, serde_json::to_vec(entry)?)?;
    archive_appimage(
        image,
        &archive,
        &stage.join("history.AppImage"),
        |source, target| fs::hard_link(source, target),
    )?;
    if let Err(error) = fs::rename(staged_metadata, &metadata) {
        let _ = fs::remove_file(&archive);
        return Err(error.into());
    }
    let payload = image.with_file_name("payload");
    let previous = stage.join("previous-payload");
    let replacement = stage.join("payload");
    let has_previous = payload.is_dir();
    let has_replacement = replacement.is_dir();
    let result = (|| -> std::io::Result<()> {
        if has_replacement {
            if has_previous {
                fs::rename(&payload, &previous)?;
            }
            if let Err(error) = fs::rename(&replacement, &payload) {
                if has_previous {
                    fs::rename(&previous, &payload)?;
                }
                return Err(error);
            }
        }
        if let Err(error) = fs::rename(staged, image) {
            if has_replacement {
                fs::rename(&payload, &replacement)?;
                if has_previous {
                    fs::rename(&previous, &payload)?;
                }
            }
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_file(archive);
        let _ = fs::remove_file(metadata);
        return Err(error.into());
    }
    for old in versions.into_iter().skip(APPIMAGE_HISTORY_LIMIT - 1) {
        let _ = fs::remove_file(history.join(format!("{old}.AppImage")));
        let _ = fs::remove_file(appimage_history_file(image, old));
    }
    Ok(())
}

fn unpack_updated_appimage(
    runner: &Runner,
    image: &std::path::Path,
    stage: &std::path::Path,
    current_uses_payload: bool,
) -> Result<()> {
    let offset = packlift::installer::appimage_offset(image)?;
    if !current_uses_payload {
        let (kind, _) = packlift::core::detect(image)?;
        return if kind == "appimage" {
            Ok(())
        } else {
            Err(PackliftError::Message(
                "The replacement is not an AppImage.".into(),
            ))
        };
    }
    let offset = offset.ok_or_else(|| {
        PackliftError::Message("The updated file is not a supported type 2 AppImage.".into())
    })?;
    let replacement = stage.join("payload");
    let mut arguments = vec!["unsquashfs".to_owned()];
    arguments.extend(packlift::installer::appimage_extract_arguments(
        offset,
        &replacement,
        image,
    ));
    runner.run(&arguments, true, true, true)?;
    let canonical = replacement.canonicalize()?;
    let app_run = replacement.join("AppRun").canonicalize()?;
    if !app_run.starts_with(&canonical) || !app_run.is_file() {
        return Err(PackliftError::Message(
            "The updated AppImage has no usable AppRun entry.".into(),
        ));
    }
    Ok(())
}

struct Section {
    source: Source,
    status: gtk::Label,
    last_checked: gtk::Label,
    details: gtk::Box,
    warning: gtk::Label,
    update: gtk::Button,
    busy: Cell<bool>,
    reboot_required: Cell<bool>,
    backend: RefCell<Option<Backend>>,
}

impl Section {
    fn new(
        source: Source,
        title: &str,
        icon_name: &str,
        panel: &gtk::Box,
        window: &adw::ApplicationWindow,
    ) -> Rc<Self> {
        let group = gtk::Box::new(gtk::Orientation::Vertical, 8);
        if source == Source::System {
            group.add_css_class("packlift-update-system");
        } else {
            group.add_css_class("packlift-update-section");
        }
        if source == Source::Flatpaks {
            group.add_css_class("packlift-update-flatpak");
        }
        if source != Source::System {
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let icon = gtk::Image::from_icon_name(icon_name);
            icon.set_pixel_size(if source == Source::Flatpaks { 40 } else { 18 });
            if source == Source::Flatpaks {
                icon.add_css_class("packlift-flatpak-update-icon");
            }
            heading.append(&icon);
            let heading_title = home_label(title, "heading");
            if source == Source::Flatpaks {
                heading_title.set_wrap(false);
                heading_title.set_single_line_mode(true);
            }
            heading.append(&heading_title);
            group.append(&heading);
        }
        let status = home_label(tr("Waiting to check for updates."), "dim-label");
        group.append(&status);
        let last_checked = home_label(&last_check_time(source), "dim-label");
        last_checked.add_css_class("caption");
        let details = gtk::Box::new(gtk::Orientation::Vertical, 8);
        details.set_visible(false);
        group.append(&details);
        let warning = home_label("", "dim-label");
        warning.set_visible(false);
        group.append(&warning);
        let update = text_button(if source == Source::System {
            tr("Update system")
        } else {
            tr("Update")
        });
        update.add_css_class("suggested-action");
        update.set_halign(gtk::Align::Fill);
        update.set_hexpand(true);
        update.set_margin_top(4);
        update.set_visible(false);
        group.append(&last_checked);
        group.append(&update);
        group.append(&operations_ui::update_progress(source));
        group.append(&automatic_preferences(source));
        panel.append(&group);
        let section = Rc::new(Self {
            source,
            status,
            last_checked,
            details,
            warning,
            update,
            busy: Cell::new(false),
            reboot_required: Cell::new(false),
            backend: RefCell::new(None),
        });
        let weak = Rc::downgrade(&section);
        let app = window.application().map(|app| app.downgrade());
        section.update.connect_clicked(move |_| {
            let (Some(section), Some(app)) = (
                weak.upgrade(),
                app.as_ref().and_then(glib::WeakRef::upgrade),
            ) else {
                return;
            };
            section.start_update(&app);
        });
        {
            let weak = Rc::downgrade(&section);
            let background = Cell::new(operations_ui::background_running(source));
            operations_ui::observe(&section.update, move || {
                if let Some(section) = weak.upgrade() {
                    let running = operations_ui::background_running(source);
                    section.update.set_sensitive(
                        !section.busy.get()
                            && !running
                            && (source != Source::System || !system_update_running()),
                    );
                    if background.replace(running) && !running {
                        invalidate_check(source);
                        section.refresh();
                    }
                }
            });
        }
        section
    }

    fn refresh(self: &Rc<Self>) {
        if self.busy.replace(true) {
            return;
        }
        self.update.set_visible(false);
        self.details.set_visible(false);
        self.warning.set_visible(false);
        self.status.set_visible(true);
        self.last_checked.set_visible(true);
        self.status.set_text(tr("Checking for updates…"));
        let source = self.source;
        let (cached, should_check) = CHECKS.with_borrow_mut(|checks| {
            let state = checks.entry(source).or_default();
            if let Some((time, result, checked_at)) = &state.cached {
                let lifetime = if result
                    .as_ref()
                    .as_ref()
                    .is_ok_and(|available| available.failed_remotes.is_empty())
                {
                    29 * 60
                } else {
                    60
                };
                if time.elapsed() < Duration::from_secs(lifetime) {
                    return (Some((result.clone(), checked_at.clone())), false);
                }
            }
            let should_check = state.waiting.is_empty();
            state.waiting.push(Rc::downgrade(self));
            (None, should_check)
        });
        if let Some((result, checked_at)) = cached {
            self.show_result(&result, &checked_at);
        }
        if should_check {
            glib::MainContext::default().spawn_local(async move {
                let result = gio::spawn_blocking(move || check(source))
                    .await
                    .map_err(|_| {
                        tr("Could not check for updates. See the Packlift log.").to_owned()
                    })
                    .and_then(|result| result.map_err(|error| error.to_string()));
                let (waiting, invalidated) = CHECKS.with_borrow_mut(|checks| {
                    let state = checks.entry(source).or_default();
                    (
                        std::mem::take(&mut state.waiting),
                        std::mem::take(&mut state.invalidated),
                    )
                });
                let waiting = waiting.into_iter().filter_map(|section| section.upgrade());
                if invalidated {
                    for section in waiting {
                        section.busy.set(false);
                        section.refresh();
                    }
                    return;
                }
                let checked_at = if result
                    .as_ref()
                    .is_ok_and(|available| available.failed_remotes.is_empty())
                {
                    record_last_check(source, now_epoch())
                } else {
                    last_check_time(source)
                };
                let result = Rc::new(result);
                CHECKS.with_borrow_mut(|checks| {
                    checks.entry(source).or_default().cached =
                        Some((Instant::now(), result.clone(), checked_at.clone()));
                });
                for section in waiting {
                    section.show_result(&result, &checked_at);
                }
            });
        }
    }

    fn show_result(&self, result: &CheckResult, checked_at: &str) {
        self.busy.set(false);
        let flatpak_state = (self.source == Source::Flatpaks).then(update_state);
        let last_installed = flatpak_state.as_ref().and_then(|state| {
            format_update_time(state[Source::Flatpaks.schedule_keys().1].as_i64())
        });
        let checked_at = last_installed.map_or_else(
            || checked_at.to_owned(),
            |time| {
                format!(
                    "{checked_at}\n{}",
                    tr("Last installed: {time}").replace("{time}", &time)
                )
            },
        );
        self.last_checked.set_text(&checked_at);
        match result {
            Ok(result) => {
                self.reboot_required
                    .set(self.source == Source::System && result.reboot_required);
                *self.backend.borrow_mut() = result.available.then_some(result.backend.clone());
                let partial = !result.failed_remotes.is_empty();
                let unsupported =
                    matches!(self.source, Source::AppImages) && result.unsupported > 0;
                let mut warnings = Vec::new();
                let mut diagnostics = result.failed_remotes.clone();
                if let Some(error) = flatpak_state.as_ref().and_then(|state| {
                    (schedule_from_state(Source::Flatpaks, state).0 > 0)
                        .then(|| state["flatpak_auto_error"].as_str())
                        .flatten()
                }) {
                    warnings.push(
                        tr("Automatic Flatpak updates could not finish. Packlift will try again.")
                            .to_owned(),
                    );
                    diagnostics.push(error.to_owned());
                }
                if partial {
                    warnings.push(if matches!(self.source, Source::Flatpaks) {
                        tr("Some Flatpak repositories could not be checked.").to_owned()
                    } else {
                        tr("Some AppImages could not be checked.").to_owned()
                    });
                }
                if unsupported {
                    warnings.push(
                        tr("{count} AppImages do not support automatic updates.")
                            .replace("{count}", &result.unsupported.to_string()),
                    );
                }
                self.warning.set_text(&warnings.join("\n"));
                self.warning.set_visible(!warnings.is_empty());
                self.warning.set_tooltip_text(
                    (!diagnostics.is_empty())
                        .then(|| diagnostics.join("\n"))
                        .as_deref(),
                );
                let status = if self.source == Source::System && result.reboot_required {
                    tr("System restart required").to_owned()
                } else if result.available && matches!(self.source, Source::Flatpaks) {
                    format_flatpak_status(result)
                } else if result.available {
                    match self.source {
                        Source::System => tr("System update available").to_owned(),
                        Source::AppImages => {
                            let count = result.packages.len();
                            if count == 1 {
                                tr("1 AppImage update available").to_owned()
                            } else {
                                tr("{count} AppImage updates available")
                                    .replace("{count}", &count.to_string())
                            }
                        }
                        Source::Flatpaks => tr("Updates available").to_owned(),
                    }
                } else if self.source == Source::System {
                    tr("System is up to date.").to_owned()
                } else if partial {
                    tr("Update check incomplete").to_owned()
                } else if matches!(self.source, Source::AppImages) && result.supported > 0 {
                    tr("All supported AppImages are up to date.").to_owned()
                } else if matches!(self.source, Source::AppImages) {
                    tr("No AppImages with automatic update support were found.").to_owned()
                } else {
                    String::new()
                };
                self.status.set_text(&status);
                self.status
                    .set_visible(result.available || partial || self.source != Source::Flatpaks);
                let items = match &result.backend {
                    Backend::Flatpaks(groups) => flatpak_items(groups),
                    Backend::AppImages(_, apps) => {
                        apps.iter().map(|target| target.item.clone()).collect()
                    }
                    Backend::System(_) => Vec::new(),
                };
                operations_ui::render_update_items(&self.details, &items);
                self.update.set_visible(should_show_update_button(
                    self.source,
                    result.available,
                    result.reboot_required,
                ));
                if self.source == Source::System {
                    self.update.set_label(if result.reboot_required {
                        tr("Reboot")
                    } else {
                        tr("Update system")
                    });
                    self.update.set_sensitive(!system_update_running());
                }
                self.last_checked.set_visible(
                    !(self.source == Source::System
                        && (result.available || result.reboot_required)),
                );
            }
            Err(error) => {
                *self.backend.borrow_mut() = None;
                self.update.set_visible(false);
                self.last_checked.set_visible(true);
                self.status.set_text(error);
            }
        }
    }

    fn start_update(self: &Rc<Self>, app: &gtk::Application) {
        if self.source == Source::System && self.reboot_required.get() {
            self.start_reboot(app);
            return;
        }
        let title = self.source.manual_title();
        if operations_ui::has_active_title(title)
            || operations_ui::has_active_title(self.source.auto_title())
            || operations_ui::background_running(self.source)
        {
            return;
        }
        let source = self.source;
        let backend = self.backend.borrow().clone();
        if backend.is_none() {
            return;
        }
        if self.busy.replace(true) {
            return;
        }
        self.status.set_text(tr("Applying updates…"));
        self.update.set_sensitive(false);
        let completed = self.clone();
        let released = self.clone();
        operations_ui::submit(
            app,
            title,
            move |log| {
                if let Some(backend) = backend {
                    apply(&backend, log).map(|_| None)
                } else {
                    Ok(None)
                }
            },
            move |result| match result {
                Ok(value) => {
                    *completed.backend.borrow_mut() = None;
                    if source == Source::System && value == Some(serde_json::Value::Bool(false)) {
                        completed
                            .status
                            .set_text(tr("No new system deployment was created; checking again."));
                    }
                    if completed.source == Source::Flatpaks {
                        edit_update_state(|state| {
                            state["flatpak_auto_error"] = serde_json::Value::Null
                        });
                    }
                    if value != Some(serde_json::Value::Bool(false)) {
                        mark_update_installed(completed.source);
                    }
                    invalidate_check(completed.source);
                }
                Err(error) => completed.status.set_text(&error.to_string()),
            },
            move || {
                released.busy.set(false);
                released.update.set_sensitive(true);
                if source == Source::System || released.status.text() == tr("Applying updates…") {
                    released.refresh();
                    if released.backend.borrow().is_none() {
                        refresh_visible_sections();
                    }
                }
            },
        );
    }

    fn start_reboot(self: &Rc<Self>, app: &gtk::Application) {
        let title = tr("Restarting system");
        if operations_ui::has_active_title(title) || self.busy.replace(true) {
            return;
        }
        self.status.set_text(tr("Restarting system…"));
        self.update.set_sensitive(false);
        let completed = self.clone();
        let released = self.clone();
        operations_ui::submit(
            app,
            title,
            move |log| {
                let runner = Runner::new(None, log)?;
                runner.write("Requesting a system reboot");
                runner.start_detached(&system_command(&["systemctl", "reboot"]))?;
                Ok(None)
            },
            move |result| match result {
                Ok(_) => invalidate_check(Source::System),
                Err(error) => completed.status.set_text(&error.to_string()),
            },
            move || {
                released.busy.set(false);
                released.update.set_sensitive(!system_update_running());
                if released.status.text() == tr("Restarting system…") {
                    released.refresh();
                }
            },
        );
    }
}

fn system_update_running() -> bool {
    operations_ui::background_running(Source::System)
        || operations_ui::has_active_title(tr("Updating system"))
        || operations_ui::has_active_title(tr("Restarting system"))
        || operations_ui::has_active_title(Source::System.auto_title())
}

fn automatic_preferences(source: Source) -> gtk::Box {
    let preferences = gtk::Box::new(gtk::Orientation::Vertical, 8);
    preferences.add_css_class("packlift-update-preferences");
    let automatic_title = tr("Install updates automatically");
    let helper = match source {
        Source::System => {
            tr("Checks and installs system updates while Packlift is open. Some updates may require a restart.")
        }
        Source::Flatpaks => tr("Updates Flatpak apps and runtimes in the background while Packlift is running."),
        Source::AppImages => tr("Updates supported AppImages while Packlift is open."),
    };
    let row = adw::SwitchRow::builder()
        .title(automatic_title)
        .subtitle(helper)
        .build();
    if source == Source::System {
        row.add_prefix(&distribution_icon(32));
    }
    let frequency = gtk::DropDown::from_strings(&[tr("Daily"), tr("Weekly"), tr("Monthly")]);
    frequency.set_valign(gtk::Align::Center);
    frequency.update_property(&[gtk::accessible::Property::Label(tr(
        "Automatic update frequency",
    ))]);
    let frequency_row = adw::ActionRow::builder().title(tr("Frequency")).build();
    frequency_row.add_suffix(&frequency);
    frequency_row.set_activatable_widget(Some(&frequency));
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.append(&row);
    list.append(&frequency_row);
    if source == Source::System {
        let startup = adw::SwitchRow::builder()
            .title(tr("Start Packlift with the system"))
            .subtitle(tr(
                "Check for updates in the background when you sign in. A tray icon shows when supported.",
            ))
            .build();
        startup.set_active(start_with_system_enabled());
        list.append(&startup);
        startup.connect_active_notify(|row| set_start_with_system(row.is_active()));
    }
    preferences.append(&list);
    if !host_access_available() {
        match source {
            Source::System => {
                row.set_sensitive(false);
                frequency_row.set_sensitive(false);
            }
            Source::Flatpaks => preferences.set_sensitive(false),
            Source::AppImages => {}
        }
    }

    let loading = Rc::new(Cell::new(false));
    let sync = {
        let (row, frequency) = (row.downgrade(), frequency.downgrade());
        let loading = loading.clone();
        move || {
            let (Some(row), Some(frequency)) = (row.upgrade(), frequency.upgrade()) else {
                return;
            };
            let (days, _) = read_schedule(source);
            loading.set(true);
            if days > 0 {
                frequency.set_selected(match days {
                    7 => 1,
                    30 => 2,
                    _ => 0,
                });
            }
            row.set_active(days > 0);
            frequency.set_sensitive(days > 0);
            loading.set(false);
        }
    };
    sync();
    preferences.connect_map(move |_| sync());

    let set_schedule = Rc::new({
        let (row, frequency) = (row.downgrade(), frequency.downgrade());
        move || {
            if loading.get() {
                return;
            }
            let (Some(row), Some(frequency)) = (row.upgrade(), frequency.upgrade()) else {
                return;
            };
            let days = if row.is_active() {
                [1, 7, 30]
                    .get(frequency.selected() as usize)
                    .copied()
                    .unwrap_or(1)
            } else {
                0
            };
            frequency.set_sensitive(days > 0);
            migrate_schedule();
            set_update_interval(source, days);
            if days == 0 {
                operations_ui::cancel_queued(source.auto_title());
            } else {
                AUTO_RETRY.with_borrow_mut(|attempts| attempts.remove(&source));
                if let Some(app) = row
                    .root()
                    .and_downcast::<gtk::Window>()
                    .and_then(|window| window.application())
                {
                    schedule_due_updates(&app);
                }
            }
        }
    });
    let toggle = set_schedule.clone();
    row.connect_active_notify(move |_| toggle());
    frequency.connect_selected_notify(move |_| set_schedule());
    preferences
}

pub(super) fn attach(
    toolbar: &adw::ToolbarView,
    header: &adw::HeaderBar,
    window: &adw::ApplicationWindow,
) {
    let Some(content) = toolbar.content() else {
        return;
    };
    toolbar.set_content(None::<&gtk::Widget>);
    let split = adw::OverlaySplitView::new();
    split.set_content(Some(&content));
    split.set_sidebar_position(gtk::PackType::End);
    split.set_min_sidebar_width(390.0);
    split.set_max_sidebar_width(520.0);
    split.set_pin_sidebar(true);
    split.set_enable_show_gesture(false);
    split.set_collapsed(true);
    split.set_show_sidebar(false);
    if window.widget_name() == "packlift-library" {
        let responsive = adw::BreakpointBin::builder()
            .width_request(360)
            .height_request(300)
            .child(&split)
            .build();
        let wide = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MinWidth,
            1200.0,
            adw::LengthUnit::Px,
        ));
        wide.add_setters(&[(&split, "collapsed", false)]);
        responsive.add_breakpoint(wide);
        toolbar.set_content(Some(&responsive));
    } else {
        toolbar.set_content(Some(&split));
    }

    let pages = gtk::Stack::new();
    let updates = gtk::ToggleButton::new();
    updates.set_child(Some(
        &adw::ButtonContent::builder()
            .icon_name("software-update-available-symbolic")
            .label(tr("Updates"))
            .build(),
    ));
    let operations_label = adw::ButtonContent::builder()
        .icon_name("view-list-symbolic")
        .label(tr("Operations"))
        .build();
    let operations = gtk::ToggleButton::new();
    operations.set_child(Some(&operations_label));
    header.pack_end(&updates);
    header.pack_end(&operations);
    let weak_label = operations_label.downgrade();
    operations_ui::observe(&operations, move || {
        if let Some(label) = weak_label.upgrade() {
            let count = operations_ui::active_count();
            label.set_label(&if count == 0 {
                tr("Operations").to_owned()
            } else {
                format!("{} ({count})", tr("Operations"))
            });
        }
    });
    if operations_ui::active_count() > 0 {
        operations_label.set_label(&format!(
            "{} ({})",
            tr("Operations"),
            operations_ui::active_count()
        ));
    }

    for (button, name) in [(&updates, "updates"), (&operations, "operations")] {
        let panel = split.downgrade();
        let stack = pages.downgrade();
        button.connect_clicked(move |_| {
            let (Some(panel), Some(stack)) = (panel.upgrade(), stack.upgrade()) else {
                return;
            };
            let was_open =
                panel.shows_sidebar() && stack.visible_child_name().as_deref() == Some(name);
            stack.set_visible_child_name(name);
            panel.set_show_sidebar(!was_open);
            // Keep the toggles in sync when switching from one panel to the other.
            panel.notify("show-sidebar");
        });
    }
    let (update_button, operation_button, stack) = (
        updates.downgrade(),
        operations.downgrade(),
        pages.downgrade(),
    );
    split.connect_show_sidebar_notify(move |panel| {
        let (Some(updates), Some(operations), Some(stack)) = (
            update_button.upgrade(),
            operation_button.upgrade(),
            stack.upgrade(),
        ) else {
            return;
        };
        let selected = stack.visible_child_name();
        updates.set_active(panel.shows_sidebar() && selected.as_deref() == Some("updates"));
        operations.set_active(panel.shows_sidebar() && selected.as_deref() == Some("operations"));
    });

    let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 12);
    sidebar.set_margin_top(16);
    sidebar.set_margin_bottom(16);
    sidebar.set_margin_start(16);
    sidebar.set_margin_end(16);
    let title = home_label(tr("Updates"), "title-2");
    sidebar.append(&title);

    let distro_module = gtk::Box::new(gtk::Orientation::Vertical, 14);
    distro_module.add_css_class("packlift-update-module");
    let distribution = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    distribution.add_css_class("packlift-update-hero");
    let distro_icon = gtk::Image::from_icon_name("computer-symbolic");
    distro_icon.set_pixel_size(42);
    distribution.append(&distro_icon);
    let distro_name = home_label(tr("Linux distribution"), "title-2");
    distro_name.set_hexpand(true);
    distro_name.set_valign(gtk::Align::Center);
    distribution.append(&distro_name);
    distro_module.append(&distribution);
    let distro_icon = distro_icon.downgrade();
    let distro_name = distro_name.downgrade();
    glib::MainContext::default().spawn_local(async move {
        if let Ok((name, icon)) = gio::spawn_blocking(distribution_identity).await {
            if let Some(label) = distro_name.upgrade() {
                label.set_text(&name);
            }
            if let Some(image) = distro_icon.upgrade() {
                let icon = gtk::gdk::Display::default()
                    .filter(|display| gtk::IconTheme::for_display(display).has_icon(&icon))
                    .map_or("computer-symbolic", |_| icon.as_str());
                image.set_icon_name(Some(icon));
            }
        }
    });
    sidebar.append(&distro_module);

    let system = Section::new(Source::System, "", "", &distro_module, window);
    let flatpaks = Section::new(
        Source::Flatpaks,
        tr("Flatpak"),
        "packlift-flatpak",
        &sidebar,
        window,
    );
    let appimages = Section::new(
        Source::AppImages,
        tr("AppImages"),
        "application-x-executable-symbolic",
        &sidebar,
        window,
    );
    let sections = [system, flatpaks, appimages];
    register_update_sections(&sections);
    operations_ui::watch_background_updates();
    ensure_auto_check_timer();
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::External)
        .child(&sidebar)
        .build();
    pages.add_named(&scroll, Some("updates"));
    let activity = gtk::Box::new(gtk::Orientation::Vertical, 12);
    activity.set_margin_top(16);
    activity.set_margin_bottom(16);
    activity.set_margin_start(16);
    activity.set_margin_end(16);
    activity.append(&home_label(tr("Operations"), "title-2"));
    activity.append(&operations_ui::panel());
    let activity_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&activity)
        .build();
    pages.add_named(&activity_scroll, Some("operations"));
    split.set_sidebar(Some(&pages));

    let refresh_all = move || {
        for section in &sections {
            section.refresh();
        }
    };
    if let Some(app) = window.application() {
        ensure_auto_update_timer(&app);
    }
    let checked = Cell::new(false);
    toolbar.connect_map(move |_| {
        if !checked.replace(true) {
            refresh_all();
        }
    });
    let panel = split.downgrade();
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            if let Some(panel) = panel.upgrade().filter(|panel| panel.shows_sidebar()) {
                panel.set_show_sidebar(false);
                return glib::Propagation::Stop;
            }
        }
        glib::Propagation::Proceed
    });
    toolbar.add_controller(keys);
}

#[cfg(test)]
mod flatpak_update_tests {
    use super::*;

    #[test]
    fn background_checks_respect_frequency_and_skip_due_installations() {
        let now = 100_000;
        for source in [Source::System, Source::Flatpaks, Source::AppImages] {
            let (interval, last) = source.schedule_keys();
            let mut state = serde_json::json!({});
            state[interval] = serde_json::json!(1);
            assert!(!background_check_due(source, &state, now));
            state[last] = serde_json::json!(now);
            assert!(background_check_due(source, &state, now));
            state[check_key(source)] = serde_json::json!(now);
            assert!(!background_check_due(source, &state, now + 1799));
            assert!(background_check_due(source, &state, now + 1800));
            state[interval] = serde_json::json!(0);
            assert!(!background_check_due(source, &state, now + 1800));
        }
    }

    #[test]
    fn rpm_ostree_no_upgrade_message_is_detected_as_a_noop() {
        assert!(rpm_ostree_reports_no_upgrade("No upgrade available."));
        assert!(rpm_ostree_reports_no_upgrade(" no upgrade available "));
        assert!(!rpm_ostree_reports_no_upgrade("Staging deployment...done"));
    }

    #[test]
    fn legacy_and_empty_flatpak_checks_do_not_consume_the_daily_installation_slot() {
        let now = 100_000;
        let mut state = serde_json::json!({
            "flatpak_interval_days": 1,
            "last_auto_update": now,
            "flatpak_last_auto_update": now,
        });
        assert!(flatpak_schedule_is_due(&state, now));
        state["flatpak_last_attempt"] = serde_json::json!(now);
        assert!(!flatpak_schedule_is_due(
            &state,
            now + FLATPAK_RETRY_SECONDS - 1
        ));
        assert!(flatpak_schedule_is_due(&state, now + FLATPAK_RETRY_SECONDS));
        state["flatpak_last_installed_update"] = serde_json::json!(now);
        assert!(!flatpak_schedule_is_due(&state, now + 86_399));
        assert!(flatpak_schedule_is_due(&state, now + 86_400));
        state["flatpak_interval_days"] = serde_json::json!(0);
        assert!(!flatpak_schedule_is_due(&state, now + 86_400));
    }

    #[test]
    fn background_and_window_writes_preserve_each_others_update_state() {
        let folder =
            std::env::temp_dir().join(format!("packlift-update-state-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("updates.json");
        let background = path.clone();
        let gate = Arc::new(std::sync::Barrier::new(2));
        let worker_gate = gate.clone();
        let worker = std::thread::spawn(move || {
            worker_gate.wait();
            edit_update_state_file(&background, |state| {
                state["flatpak_last_attempt"] = serde_json::json!(3);
            })
            .unwrap();
        });
        gate.wait();
        edit_update_state_file(&path, |state| {
            state["flatpak_interval_days"] = serde_json::json!(7);
        })
        .unwrap();
        worker.join().unwrap();
        let state = read_update_state(&path);
        assert_eq!(state["flatpak_last_attempt"], 3);
        assert_eq!(state["flatpak_interval_days"], 7);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn system_update_button_is_hidden_when_the_last_check_found_nothing() {
        crate::with_gtk_test(|| {
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let window = adw::ApplicationWindow::builder().build();
            let section = Section::new(Source::System, "", "", &panel, &window);
            section.show_result(
                &Ok(Available {
                    available: false,
                    reboot_required: false,
                    backend: Backend::System(SystemUpdater::RpmOstree),
                    packages: vec![],
                    runtime_updates: 0,
                    failed_remotes: vec![],
                    unsupported: 0,
                    supported: 1,
                }),
                "Checked",
            );
            assert!(!section.update.is_visible());
            assert_eq!(section.status.text(), tr("System is up to date."));
        });
    }

    #[test]
    fn update_button_is_shown_only_for_available_updates_or_a_required_reboot() {
        assert!(!should_show_update_button(Source::System, false, false));
        assert!(should_show_update_button(Source::System, true, false));
        assert!(should_show_update_button(Source::System, false, true));
        assert!(!should_show_update_button(Source::Flatpaks, false, true));
        assert!(!should_show_update_button(Source::AppImages, false, false));
    }

    #[test]
    fn staged_rpm_ostree_deployment_replaces_update_button_with_reboot() {
        crate::with_gtk_test(|| {
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let window = adw::ApplicationWindow::builder().build();
            let section = Section::new(Source::System, "", "", &panel, &window);
            section.show_result(
                &Ok(Available {
                    available: false,
                    reboot_required: true,
                    backend: Backend::System(SystemUpdater::RpmOstree),
                    packages: vec![],
                    runtime_updates: 0,
                    failed_remotes: vec![],
                    unsupported: 0,
                    supported: 1,
                }),
                "Checked",
            );
            assert_eq!(section.update.label().as_deref(), Some(tr("Reboot")));
            assert!(section.update.is_visible());
            assert!(section.update.is_sensitive());
            assert_eq!(section.status.text(), tr("System restart required"));
            assert!(!section.last_checked.is_visible());
        });
    }

    #[test]
    fn rpm_ostree_status_reports_only_staged_deployments_as_reboot_required() {
        assert!(rpm_ostree_has_staged_deployment(
            r#"{"deployments":[{"checksum":"next","staged":true},{"checksum":"booted","staged":false}]}"#
        ));
        assert!(!rpm_ostree_has_staged_deployment(
            r#"{"deployments":[{"checksum":"booted","staged":false}]}"#
        ));
        assert!(!rpm_ostree_has_staged_deployment("not json"));
    }

    #[test]
    fn available_flatpak_updates_show_a_manual_button_even_after_a_partial_check() {
        crate::with_gtk_test(|| {
            let panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let window = adw::ApplicationWindow::builder().build();
            let section = Section::new(
                Source::Flatpaks,
                "Flatpak",
                "system-software-update",
                &panel,
                &window,
            );
            let result = Ok(Available {
                available: true,
                reboot_required: false,
                backend: Backend::Flatpaks(vec![UpdateGroup {
                    scope: "--user",
                    origin: "flathub".into(),
                    refs: vec!["app/org.example.App/x86_64/stable".into()],
                    versions: Default::default(),
                }]),
                packages: vec!["org.example.App".into()],
                runtime_updates: 0,
                failed_remotes: vec!["--system: offline".into()],
                unsupported: 0,
                supported: 0,
            });
            section.show_result(&result, "Checked");
            assert!(section.update.is_visible());
            assert!(section.warning.is_visible());
            assert!(section.backend.borrow().is_some());
        });
    }
}

#[cfg(test)]
mod appimage_tests {
    use super::*;

    #[test]
    fn direct_download_version_is_specific_to_the_source() {
        let source = "https://example.org/test.AppImage";
        let record = serde_json::json!({
            "appimage_direct_version": {"source": source, "version": "etag:version-one"}
        });
        assert!(direct_version_matches(&record, source, "etag:version-one"));
        assert!(!direct_version_matches(&record, source, "etag:version-two"));
        assert!(!direct_version_matches(
            &record,
            "https://example.net/test.AppImage",
            "etag:version-one"
        ));
        assert!(!direct_version_matches(
            &serde_json::json!({}),
            source,
            "etag:version-one"
        ));
    }

    #[test]
    fn appimage_history_copies_when_hard_links_are_unavailable() {
        let dir =
            std::env::temp_dir().join(format!("packlift-history-copy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let image = dir.join("program.AppImage");
        let copy = dir.join("saved.AppImage");
        let temporary = dir.join("temporary.AppImage");
        fs::write(&image, "old image").unwrap();
        archive_appimage(&image, &copy, &temporary, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        })
        .unwrap();
        fs::write(image, "new image").unwrap();
        assert_eq!(fs::read_to_string(copy).unwrap(), "old image");
        assert!(!temporary.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn running_extracted_appimage_is_found_by_its_environment() {
        let dir =
            std::env::temp_dir().join(format!("packlift-running-appimage-{}", std::process::id()));
        fs::create_dir_all(dir.join("payload")).unwrap();
        let image = dir.join("program.AppImage");
        fs::write(&image, "").unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .env("APPDIR", dir.join("payload"))
            .spawn()
            .unwrap();
        let running = appimage_running(&image);
        let host_result = std::process::Command::new("bash")
            .args(["-c", HOST_APPIMAGE_PROCESS_CHECK, "packlift"])
            .arg(image.canonicalize().unwrap())
            .arg(dir.join("payload").canonicalize().unwrap())
            .output()
            .unwrap();
        let _ = child.kill();
        child.wait().unwrap();
        assert!(running);
        assert_eq!(host_result.stdout, b"running");
        assert!(!appimage_running(&image));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn appimage_history_keeps_three_versions_and_rolls_back_on_swap_failure() {
        let dir =
            std::env::temp_dir().join(format!("packlift-image-history-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let image = dir.join("program.AppImage");
        let payload = dir.join("payload");
        fs::create_dir(&payload).unwrap();
        fs::write(&image, b"0").unwrap();
        fs::write(payload.join("AppRun"), b"0").unwrap();

        for version in 1..=5 {
            let stage = dir.join("stage");
            fs::create_dir_all(stage.join("payload")).unwrap();
            let staged = stage.join("program.AppImage");
            fs::write(&staged, version.to_string()).unwrap();
            fs::write(stage.join("payload/AppRun"), version.to_string()).unwrap();
            fs::write(
                stage.join("payload/example.desktop"),
                format!("[Desktop Entry]\nX-AppImage-Version={version}\n"),
            )
            .unwrap();
            let entry = current_appimage_history(&image, Some("test-source")).unwrap();
            commit_appimage(&image, &staged, &stage, &entry).unwrap();
            fs::remove_dir_all(stage).unwrap();
        }
        let versions = appimage_versions(&image).unwrap();
        let history = dir.join("versions");
        assert_eq!(versions.len(), 3);
        for (version, expected) in versions.iter().zip(["4", "3", "2"]) {
            let metadata = read_appimage_history(&image, *version).unwrap();
            assert_eq!(metadata.version.as_deref(), Some(expected));
            assert_eq!(metadata.source.as_deref(), Some("test-source"));
            assert_eq!(
                metadata.sha256,
                packlift::system::sha256(&history.join(format!("{version}.AppImage"))).unwrap()
            );
            assert_eq!(
                fs::read_to_string(history.join(format!("{version}.AppImage"))).unwrap(),
                expected
            );
        }
        let stage = dir.join("stage");
        fs::create_dir_all(stage.join("payload")).unwrap();
        fs::write(stage.join("payload/AppRun"), "replacement").unwrap();
        assert!(commit_appimage(
            &image,
            &stage.join("missing.AppImage"),
            &stage,
            &current_appimage_history(&image, None).unwrap()
        )
        .is_err());
        assert_eq!(fs::read_to_string(&image).unwrap(), "5");
        assert_eq!(fs::read_to_string(payload.join("AppRun")).unwrap(), "5");
        assert_eq!(appimage_versions(&image).unwrap(), versions);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn appimage_check_and_apply_use_the_same_custom_source() {
        let mut target = AppImageUpdate {
            item: Default::default(),
            id: "0123456789abcdef0123".into(),
            path: "/tmp/file with spaces.AppImage".into(),
            source: Some("zsync|https://example.com/app.AppImage.zsync".into()),
            download: None,
        };
        for mode in ["--check-for-update", "--overwrite"] {
            assert_eq!(
                target.command("appimageupdate", mode),
                [
                    "appimageupdate",
                    mode,
                    "--update-info=zsync|https://example.com/app.AppImage.zsync",
                    "--",
                    "/tmp/file with spaces.AppImage",
                ]
            );
        }
        target.source = None;
        assert_eq!(
            target.command("appimageupdate", "--check-for-update"),
            [
                "appimageupdate",
                "--check-for-update",
                "--",
                "/tmp/file with spaces.AppImage"
            ]
        );
    }
}
