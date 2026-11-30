use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    path::Path,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::Duration,
};

use adw::prelude::*;
use fs2::FileExt;
use packlift::{
    core::{PackliftError, Result},
    system::{packlift_data_dir, with_cancellation_token, LogHandler},
};

use crate::{home_label, i18n::tr, text_button};

type Task = Box<dyn FnOnce(LogHandler) -> Result<Option<serde_json::Value>> + Send>;
type Complete = Box<dyn FnOnce(Result<Option<serde_json::Value>>)>;
type Changed = Box<dyn Fn()>;

struct Operation {
    id: u64,
    title: String,
    phase: Phase,
    progress: Progress,
    error: String,
    cancellation: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Queued,
    Running,
    Done,
    Failed,
    Canceled,
}

struct Pending {
    id: u64,
    task: Task,
    completed: Complete,
    released: Box<dyn FnOnce()>,
    cancellation: Arc<AtomicBool>,
}

thread_local! {
    static NEXT: Cell<u64> = const { Cell::new(0) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static PENDING: RefCell<VecDeque<Pending>> = const { RefCell::new(VecDeque::new()) };
    static HISTORY: RefCell<Vec<Operation>> = const { RefCell::new(Vec::new()) };
    static LISTENERS: RefCell<Vec<(glib::WeakRef<gtk::Widget>, Rc<Changed>)>> = const { RefCell::new(Vec::new()) };
    static BACKGROUND_SYSTEM_PROGRESS: Cell<Option<Progress>> = const { Cell::new(None) };
    static BACKGROUND_WATCH_STARTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn publish_background_system_update<T>(
    log: LogHandler,
    task: impl FnOnce(LogHandler) -> Result<T>,
) -> Result<T> {
    let data = packlift_data_dir();
    fs::create_dir_all(&data)?;
    let lock = open_system_progress_lock(&data)?;
    FileExt::try_lock_exclusive(&lock)?;
    let path = data.join("system-update.progress");
    let _ = fs::remove_file(&path);
    let write_lock = Mutex::new(());
    task(Arc::new(move |line| {
        log(line);
        if system_progress(line).is_some() {
            if let Ok(_guard) = write_lock.lock() {
                let temporary = path.with_extension("tmp");
                if fs::write(&temporary, line).is_ok() {
                    let _ = fs::rename(temporary, &path);
                }
            }
        }
    }))
}

fn open_system_progress_lock(data: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join("system-update.lock"))
}

fn read_background_system_progress(data: &Path) -> Option<Progress> {
    let lock = fs::File::open(data.join("system-update.lock")).ok()?;
    if FileExt::try_lock_shared(&lock).err()?.kind() != std::io::ErrorKind::WouldBlock {
        return None;
    }
    let progress = fs::read_to_string(data.join("system-update.progress"))
        .ok()
        .and_then(|line| system_progress(&line));
    Some(progress.unwrap_or(Progress::PREPARING))
}

pub(super) fn background_system_update_running() -> bool {
    BACKGROUND_SYSTEM_PROGRESS.with(|progress| progress.get().is_some())
}

pub(super) fn watch_background_system_update() {
    if BACKGROUND_WATCH_STARTED.with(|started| started.replace(true)) {
        return;
    }
    let data = packlift_data_dir();
    let refresh = move || {
        let progress = read_background_system_progress(&data);
        let changed = BACKGROUND_SYSTEM_PROGRESS.with(|state| state.replace(progress) != progress);
        if changed {
            notify();
        }
    };
    refresh();
    glib::timeout_add_seconds_local(1, move || {
        refresh();
        glib::ControlFlow::Continue
    });
}

pub(super) fn observe(widget: &impl IsA<gtk::Widget>, callback: impl Fn() + 'static) {
    LISTENERS.with_borrow_mut(|listeners| {
        listeners.retain(|(owner, _)| owner.upgrade().is_some());
        listeners.push((
            widget.upcast_ref::<gtk::Widget>().downgrade(),
            Rc::new(Box::new(callback)),
        ));
    });
}

fn notify() {
    let callbacks = LISTENERS.with_borrow_mut(|listeners| {
        listeners.retain(|(owner, _)| owner.upgrade().is_some());
        listeners
            .iter()
            .map(|(_, callback)| callback.clone())
            .collect::<Vec<_>>()
    });
    for callback in callbacks {
        callback();
    }
}

fn phase(id: u64, action: impl FnOnce(&mut Operation)) {
    HISTORY.with_borrow_mut(|history| {
        if let Some(entry) = history.iter_mut().find(|entry| entry.id == id) {
            action(entry);
        }
    });
    notify();
}

pub(super) fn submit(
    app: &gtk::Application,
    title: &str,
    task: impl FnOnce(LogHandler) -> Result<Option<serde_json::Value>> + Send + 'static,
    completed: impl FnOnce(Result<Option<serde_json::Value>>) + 'static,
    released: impl FnOnce() + 'static,
) -> u64 {
    let id = NEXT.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    let hold = app.hold();
    HISTORY.with_borrow_mut(|history| {
        history.retain(|entry| {
            entry.id.saturating_add(30) >= id
                || matches!(entry.phase, Phase::Queued | Phase::Running)
        });
        history.push(Operation {
            id,
            title: title.to_owned(),
            phase: Phase::Queued,
            progress: Progress::PREPARING,
            error: String::new(),
            cancellation: Arc::new(AtomicBool::new(false)),
        });
    });
    let cancellation = HISTORY.with_borrow(|history| {
        history
            .iter()
            .find(|entry| entry.id == id)
            .unwrap()
            .cancellation
            .clone()
    });
    PENDING.with_borrow_mut(|queue| {
        queue.push_back(Pending {
            id,
            task: Box::new(task),
            completed: Box::new(completed),
            released: Box::new(move || {
                released();
                drop(hold);
            }),
            cancellation,
        })
    });
    notify();
    start_next();
    id
}

fn start_next() {
    if ACTIVE.with(Cell::get) {
        return;
    }
    let Some(Pending {
        id,
        task,
        completed,
        released,
        cancellation,
    }) = PENDING.with_borrow_mut(VecDeque::pop_front)
    else {
        return;
    };
    ACTIVE.with(|active| active.set(true));
    phase(id, |entry| entry.phase = Phase::Running);
    let (sender, receiver) = mpsc::channel();
    let progress_tracker = Arc::new(Mutex::new(ProgressTracker::default()));
    let worker = gio::spawn_blocking(move || {
        with_cancellation_token(cancellation, || {
            task(Arc::new(move |line| {
                let progress = progress_tracker
                    .lock()
                    .ok()
                    .and_then(|mut tracker| describe_progress_with_tracker(line, &mut tracker));
                if let Some(progress) = progress {
                    let _ = sender.send(progress);
                }
            }))
        })
    });
    let timer = glib::timeout_add_local(Duration::from_millis(160), move || {
        if let Some(progress) = receiver.try_iter().last() {
            let changed = HISTORY.with_borrow(|history| {
                history
                    .iter()
                    .any(|entry| entry.id == id && entry.progress != progress)
            });
            if changed {
                phase(id, |entry| entry.progress = progress);
            }
        }
        glib::ControlFlow::Continue
    });
    glib::MainContext::default().spawn_local(async move {
        let result = worker.await.unwrap_or_else(|_| {
            Err(PackliftError::Message(
                tr("The operation ended unexpectedly.").into(),
            ))
        });
        timer.remove();
        phase(id, |entry| match &result {
            Ok(_) => {
                entry.phase = Phase::Done;
            }
            Err(error) => {
                entry.phase = if error.to_string() == "Operation canceled." {
                    Phase::Canceled
                } else {
                    Phase::Failed
                };
                entry.error = error.to_string();
            }
        });
        completed(result);
        released();
        ACTIVE.with(|active| active.set(false));
        start_next();
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Progress {
    stage: &'static str,
    explanation: &'static str,
    item: Option<(u32, u32)>,
    percent: Option<u8>,
    downloaded: Option<u64>,
    download_total: Option<u64>,
}

impl Progress {
    const PREPARING: Self = Self::stage(
        "Preparing the operation",
        "Packlift is getting everything ready.",
    );

    const fn stage(stage: &'static str, explanation: &'static str) -> Self {
        Self {
            stage,
            explanation,
            item: None,
            percent: None,
            downloaded: None,
            download_total: None,
        }
    }
}

fn describe_progress(line: &str) -> Option<Progress> {
    let line = line.trim();
    if let Some(progress) = system_progress(line) {
        return Some(progress);
    }
    // Flatpak's non-terminal output reports progress for one component at a time.
    for (verb, stage, explanation) in [
        (
            "Installing",
            "Installing Flatpak components",
            "Downloading and deploying the app and any required runtimes.",
        ),
        (
            "Updating",
            "Updating Flatpak components",
            "Downloading and applying new versions of apps and runtimes.",
        ),
        (
            "Uninstalling",
            "Removing a Flatpak component",
            "Removing the selected installation from Flatpak.",
        ),
    ] {
        if let Some((head, tail)) = line
            .strip_prefix(verb)
            .and_then(|rest| rest.split_once('…').or_else(|| rest.split_once("...")))
        {
            let item = if head.trim().is_empty() {
                None
            } else {
                let (current, total) = head.trim().split_once('/')?;
                let (current, total) = (current.parse::<u32>().ok()?, total.parse::<u32>().ok()?);
                if current == 0 || current > total {
                    return None;
                }
                Some((current, total))
            };
            let percent = tail
                .split_whitespace()
                .find_map(|word| word.strip_suffix('%')?.parse::<u8>().ok())
                .filter(|value| *value <= 100);
            let (downloaded, download_total) = transfer_sizes(tail);
            return Some(Progress {
                item,
                percent,
                downloaded,
                download_total,
                ..Progress::stage(stage, explanation)
            });
        }
    }

    for (prefix, stage, explanation) in [
        (
            "Preparing Flatpak installation",
            "Preparing Flatpak installation",
            "Checking the selected repository and resolving dependencies.",
        ),
        (
            "Checking Flatpak updates",
            "Checking for Flatpak updates",
            "Looking for new versions in the configured repositories.",
        ),
        (
            "Updating Flatpaks for my account",
            "Updating Flatpaks for my account",
            "Checking and applying updates in your personal installation.",
        ),
        (
            "Updating system Flatpaks",
            "Updating system Flatpaks",
            "Checking and applying updates in the shared installation.",
        ),
        (
            "Refreshing Flatpak state",
            "Finishing the installation",
            "Checking that the app is available to open.",
        ),
        (
            "Checking AppImage updates",
            "Checking for AppImage updates",
            "Looking for a newer version of the installed file.",
        ),
        (
            "Applying AppImage update",
            "Updating AppImage files",
            "Downloading and replacing the installed file.",
        ),
        (
            "Analyzing package",
            "Analyzing the package",
            "Reading the package metadata and identifying its format.",
        ),
        (
            "Checking package compatibility",
            "Checking compatibility",
            "Checking the package architecture and how it can run on this system.",
        ),
        (
            "Preparing the ",
            "Preparing the installation environment",
            "Setting up the runtime or container required to run the app.",
        ),
        (
            "Downloading package dependencies",
            "Downloading dependencies",
            "Fetching files the app needs to run.",
        ),
        (
            "Running the Windows installer",
            "Running the Windows installer",
            "Follow the instructions in the installer if it asks for input.",
        ),
        (
            "Looking for the installed Windows executable",
            "Finding the installed program",
            "Looking for the executable to add to your library.",
        ),
        (
            "Creating application menu",
            "Creating application shortcuts",
            "Adding the app to your desktop menu.",
        ),
        (
            "Registering the application",
            "Adding the app to your library",
            "Saving the information Packlift needs to open the app.",
        ),
        (
            "Removing the installed program",
            "Removing the program",
            "Removing the installation and its shortcuts.",
        ),
        (
            "Installing",
            "Installing the program",
            "Copying the program files to the selected installation.",
        ),
    ] {
        if line.starts_with(prefix) {
            return Some(Progress::stage(stage, explanation));
        }
    }
    None
}

#[derive(Default)]
struct ProgressTracker {
    ostree_chunk_count: Option<u32>,
    ostree_download_total: Option<u64>,
    ostree_downloaded: u64,
}

fn describe_progress_with_tracker(line: &str, tracker: &mut ProgressTracker) -> Option<Progress> {
    let line = line.trim();
    if let Some((chunks, total)) = ostree_chunk_download_total(line) {
        tracker.ostree_chunk_count = Some(chunks);
        tracker.ostree_download_total = Some(total);
        tracker.ostree_downloaded = 0;
        return Some(Progress {
            downloaded: Some(0),
            download_total: Some(total),
            ..Progress::stage(
                "Downloading system update",
                "Receiving files for the system update.",
            )
        });
    }
    if let Some((current, total, bytes)) = ostree_completed_chunk(line) {
        if tracker.ostree_chunk_count == Some(total) {
            tracker.ostree_downloaded = tracker.ostree_downloaded.saturating_add(bytes);
            let percent = tracker
                .ostree_download_total
                .filter(|total| *total > 0)
                .map(|total| {
                    ((u128::from(tracker.ostree_downloaded) * 100) / u128::from(total)) as u8
                })
                .unwrap_or_else(|| ((u64::from(current) * 100) / u64::from(total)) as u8);
            return Some(Progress {
                item: Some((current, total)),
                percent: Some(percent.min(100)),
                downloaded: Some(tracker.ostree_downloaded),
                download_total: tracker.ostree_download_total,
                ..Progress::stage(
                    "Downloading system update",
                    "Receiving files for the system update.",
                )
            });
        }
    }
    describe_progress(line)
}

fn ostree_chunk_download_total(line: &str) -> Option<(u32, u64)> {
    let size = line.strip_prefix("ostree chunk layers needed: ")?;
    let (count, size) = size.split_once('(')?;
    let count = count.trim().parse::<u32>().ok()?;
    let size = size.trim().trim_end_matches(')');
    let (total, _) = transfer_sizes(size);
    Some((count, total?))
}

fn ostree_completed_chunk(line: &str) -> Option<(u32, u32, u64)> {
    let line = line.strip_prefix('[')?;
    let (count, detail) = line.split_once("] Fetching ostree chunk ")?;
    if !(detail.ends_with("...done") || detail.ends_with("…done")) {
        return None;
    }
    let (current, total) = count.split_once('/')?;
    let (current, total) = (current.parse::<u32>().ok()?, total.parse::<u32>().ok()?);
    if current == 0 || current > total {
        return None;
    }
    let size = detail.split_once('(')?.1.split_once(')')?.0;
    let (bytes, _) = transfer_sizes(size);
    Some((current, total, bytes?))
}

fn system_progress(line: &str) -> Option<Progress> {
    let line = line.trim();
    if let Some((current, total)) = rpm_ostree_chunk_progress(line) {
        return Some(Progress {
            item: Some((current, total)),
            percent: Some(((u64::from(current) * 100) / u64::from(total)) as u8),
            ..Progress::stage(
                "Downloading system update",
                "Receiving files for the system update.",
            )
        });
    }
    let (stage, explanation) =
        if line == "Requesting a system reboot" || line.starts_with("Restarting system") {
            (
                "Restarting system",
                "The system is restarting to finish applying updates.",
            )
        } else if line == "Checking for system updates" || line.starts_with("Scanning metadata:") {
            (
                "Checking for system updates",
                "Looking for a new system version or package updates.",
            )
        } else if line == "Staging the system update"
            || line.starts_with("Writing objects:")
            || line.starts_with("Staging deployment")
            || line.starts_with("Writing deploy")
            || line.starts_with("Creating deployment")
        {
            (
                "Staging the system update",
                "Preparing a new system deployment. A restart applies it.",
            )
        } else if line.starts_with("Receiving ")
            || [
                "Downloading packages",
                "Downloading image",
                "Downloading layer",
                "Fetching layer",
            ]
            .iter()
            .any(|prefix| line.starts_with(prefix))
            || line
                .strip_prefix("Status:")
                .is_some_and(|state| state.trim().starts_with("Downloading"))
        {
            (
                "Downloading system update",
                "Receiving files for the system update.",
            )
        } else if line == "Installing system updates"
            || line.starts_with("Percentage:")
            || line.starts_with("Checking out ")
            || line.starts_with("Importing ")
            || line.starts_with("Applying system")
            || line.strip_prefix("Status:").is_some_and(|state| {
                let state = state.trim();
                ["Installing", "Updating", "Committing", "Testing changes"]
                    .iter()
                    .any(|prefix| state.starts_with(prefix))
            })
        {
            (
                "Installing system updates",
                "Downloading and applying system package updates.",
            )
        } else {
            return None;
        };
    let (downloaded, download_total) =
        transfer_sizes(line.rsplit_once("/s ").map_or(line, |(_, amount)| amount));
    let percent = line
        .strip_prefix("Percentage:")
        .and_then(|value| value.trim().trim_end_matches('%').parse::<u8>().ok())
        .or_else(|| {
            line.split_whitespace()
                .find_map(|word| word.strip_suffix('%')?.parse::<u8>().ok())
        })
        .filter(|value| *value <= 100)
        .or_else(|| {
            let (downloaded, total) = (downloaded?, download_total?);
            (total > 0 && downloaded <= total)
                .then(|| ((u128::from(downloaded) * 100) / u128::from(total)) as u8)
        });
    Some(Progress {
        percent,
        downloaded,
        download_total,
        ..Progress::stage(stage, explanation)
    })
}

fn rpm_ostree_chunk_progress(line: &str) -> Option<(u32, u32)> {
    let line = line.strip_prefix('[')?;
    let (count, detail) = line.split_once("] Fetching ostree chunk ")?;
    if !(detail.ends_with("...done") || detail.ends_with("…done")) {
        return None;
    }
    let (current, total) = count.split_once('/')?;
    let (current, total) = (current.parse::<u32>().ok()?, total.parse::<u32>().ok()?);
    (current > 0 && current <= total).then_some((current, total))
}

fn transfer_sizes(text: &str) -> (Option<u64>, Option<u64>) {
    static SIZE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)(\d+(?:\.\d+)?)[ \t\u{a0}\u{202f}]*(bytes?|[KMGT]i?B|B)\b\s*$")
            .unwrap()
    });
    let size = |value: &str| {
        let parts = SIZE.captures(value)?;
        let number = parts[1].parse::<f64>().ok()?;
        let unit = parts[2].to_ascii_lowercase();
        let power = match unit.as_bytes().first() {
            Some(b'k') => 1,
            Some(b'm') => 2,
            Some(b'g') => 3,
            Some(b't') => 4,
            _ => 0,
        };
        let base: f64 = if unit.contains('i') { 1024.0 } else { 1000.0 };
        let bytes = number * base.powi(power);
        (bytes.is_finite() && bytes <= u64::MAX as f64).then_some(bytes.round() as u64)
    };
    if let Some((received, total)) = text.rsplit_once('/').or_else(|| text.rsplit_once(" of ")) {
        if let (Some(received), Some(total)) = (size(received), size(total)) {
            return (Some(received), Some(total));
        }
    }
    (size(text), None)
}
fn cancel(id: u64) {
    let pending = PENDING.with_borrow_mut(|queue| {
        let index = queue.iter().position(|entry| entry.id == id)?;
        queue.remove(index)
    });
    if let Some(pending) = pending {
        phase(id, |entry| entry.phase = Phase::Canceled);
        (pending.released)();
        return;
    }
    HISTORY.with_borrow(|history| {
        if let Some(entry) = history
            .iter()
            .find(|entry| entry.id == id && entry.phase == Phase::Running)
        {
            entry.cancellation.store(true, Ordering::Relaxed);
        }
    });
}

pub(super) fn cancel_queued(title: &str) {
    let id = HISTORY.with_borrow(|history| {
        history
            .iter()
            .find(|entry| entry.title == title && entry.phase == Phase::Queued)
            .map(|entry| entry.id)
    });
    if let Some(id) = id {
        cancel(id);
    }
}

pub(super) fn panel() -> gtk::Box {
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let background = gtk::Box::new(gtk::Orientation::Vertical, 8);
    background.add_css_class("packlift-update-section");
    let title = tr("Automatic system updates");
    background.append(&operation_title_label(title));
    let background_card = RunningCard::new(&background, title);
    panel.append(&background);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    panel.append(&list);
    let mut layout = None;
    let mut running = None;
    let weak = list.downgrade();
    let background = background.downgrade();
    let refresh = move || {
        let Some(list) = weak.upgrade() else {
            return;
        };
        let progress = BACKGROUND_SYSTEM_PROGRESS.with(Cell::get);
        if let Some(background) = background.upgrade() {
            background.set_visible(progress.is_some());
            if let Some(progress) = progress {
                background_card.update(progress);
            }
        }
        HISTORY.with_borrow(|history| {
            let active = history
                .iter()
                .filter(|entry| matches!(entry.phase, Phase::Running | Phase::Queued));
            let recent = history
                .iter()
                .rev()
                .filter(|entry| !matches!(entry.phase, Phase::Running | Phase::Queued));
            let entries = active.chain(recent).collect::<Vec<_>>();
            let next = entries
                .iter()
                .map(|entry| (entry.id, entry.phase))
                .collect::<Vec<_>>();
            if layout.as_ref() != Some(&next) {
                running = rebuild(&list, &entries);
                layout = Some(next);
            }
            list.set_visible(progress.is_none() || !entries.is_empty());
            if let (Some(widgets), Some(entry)) = (
                &running,
                entries.iter().find(|entry| entry.phase == Phase::Running),
            ) {
                widgets.update(entry.progress);
            }
        });
    };
    let refresh = Rc::new(RefCell::new(refresh));
    (refresh.borrow_mut())();
    observe(&panel, move || (refresh.borrow_mut())());
    panel
}

pub(super) fn track(slot: &gtk::Box, id: u64, title: &str) {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 7);
    let card = RunningCard::new(&container, title);
    slot.append(&container);
    let container_ref = container.downgrade();
    let refresh = move || {
        if container_ref.upgrade().is_none() {
            return;
        }
        HISTORY.with_borrow(|history| {
            let Some(entry) = history.iter().find(|entry| entry.id == id) else {
                return;
            };
            let progress = match entry.phase {
                Phase::Queued => Progress::stage(
                    "In the operations queue",
                    "Installation will start when the current operation finishes.",
                ),
                Phase::Running => entry.progress,
                _ => return,
            };
            card.update(progress);
        });
    };
    refresh();
    observe(&container, refresh);
}

struct RunningCard {
    stage: gtk::Label,
    explanation: gtk::Label,
    spinner: gtk::Spinner,
    measurement: gtk::Label,
    bar: gtk::ProgressBar,
}

impl RunningCard {
    fn new(card: &gtk::Box, title: &str) -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = gtk::Spinner::new();
        spinner.set_valign(gtk::Align::Center);
        row.append(&spinner);
        let stage = home_label("", "heading");
        row.append(&stage);
        card.append(&row);
        let explanation = home_label("", "dim-label");
        card.append(&explanation);
        let measurement = home_label("", "caption");
        measurement.add_css_class("dim-label");
        card.append(&measurement);
        let bar = gtk::ProgressBar::new();
        bar.update_property(&[gtk::accessible::Property::Label(title)]);
        card.append(&bar);
        Self {
            stage,
            explanation,
            spinner,
            measurement,
            bar,
        }
    }

    fn update(&self, progress: Progress) {
        self.stage.set_text(tr(progress.stage));
        self.explanation.set_text(tr(progress.explanation));
        let mut details = Vec::new();
        if let Some((current, total)) = progress.item {
            let label = if progress.stage == "Downloading system update" {
                "Downloaded chunk {current} of {total}"
            } else {
                "Component {current} of {total}"
            };
            details.push(
                tr(label)
                    .replace("{current}", &current.to_string())
                    .replace("{total}", &total.to_string()),
            );
        }
        if let Some(percent) = progress.percent {
            details.push(
                if progress.item.is_some() && progress.stage != "Downloading system update" {
                    tr("{percent}% of this component").replace("{percent}", &percent.to_string())
                } else {
                    format!("{percent}%")
                },
            );
            self.bar.set_fraction(f64::from(percent) / 100.0);
        }
        if let Some(downloaded) = progress.downloaded {
            let amount = glib::format_size(downloaded);
            details.push(if let Some(total) = progress.download_total {
                tr("Downloaded {amount} of {total}")
                    .replace("{amount}", &amount)
                    .replace("{total}", &glib::format_size(total))
            } else {
                tr("Downloaded {amount}").replace("{amount}", &amount)
            });
        }
        self.measurement.set_text(&details.join(" · "));
        self.measurement.set_visible(!details.is_empty());
        self.bar.set_visible(progress.percent.is_some());
        self.spinner.set_visible(progress.percent.is_none());
        self.spinner.set_spinning(progress.percent.is_none());
    }
}

fn rebuild(list: &gtk::Box, entries: &[&Operation]) -> Option<RunningCard> {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    if entries.is_empty() {
        list.append(&home_label(tr("No recent operations"), "dim-label"));
    }
    let mut running = None;
    let mut waiting = 0;
    for entry in entries {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("packlift-update-section");
        card.append(&operation_title_label(&entry.title));
        match entry.phase {
            Phase::Running => {
                running = Some(RunningCard::new(&card, &entry.title));
                let button = text_button(tr("Cancel"));
                button.set_halign(gtk::Align::End);
                let id = entry.id;
                button.connect_clicked(move |_| cancel(id));
                card.append(&button);
            }
            Phase::Queued => {
                waiting += 1;
                let status = tr("Waiting in queue · Position {position}")
                    .replace("{position}", &waiting.to_string());
                card.append(&home_label(&status, "dim-label"));
                let button = text_button(tr("Cancel"));
                button.set_halign(gtk::Align::End);
                let id = entry.id;
                button.connect_clicked(move |_| cancel(id));
                card.append(&button);
            }
            Phase::Done => card.append(&home_label(tr("Completed"), "dim-label")),
            Phase::Canceled => card.append(&home_label(tr("Canceled"), "dim-label")),
            Phase::Failed => {
                card.append(&home_label(tr("Failed"), "error"));
                let details = gtk::Expander::new(Some(tr("Details")));
                let message = home_label(&entry.error, "error");
                message.set_selectable(true);
                details.set_child(Some(&message));
                card.append(&details);
            }
        }
        list.append(&card);
    }
    running
}

fn operation_title_label(title: &str) -> gtk::Label {
    let label = home_label(title, "heading");
    label.set_hexpand(true);
    label.set_wrap_mode(gtk::pango::WrapMode::Word);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(48);
    label
}

pub(super) fn has_active_title(title: &str) -> bool {
    HISTORY.with_borrow(|history| {
        history.iter().any(|entry| {
            entry.title == title && matches!(entry.phase, Phase::Running | Phase::Queued)
        })
    })
}

pub(super) fn active_count() -> usize {
    HISTORY.with_borrow(|history| {
        history
            .iter()
            .filter(|entry| matches!(entry.phase, Phase::Running | Phase::Queued))
            .count()
    }) + usize::from(background_system_update_running())
}

pub(super) fn attach_button(header: &adw::HeaderBar) {
    let button = gtk::MenuButton::builder()
        .icon_name("view-list-symbolic")
        .tooltip_text(tr("Operations"))
        .build();
    let popover = gtk::Popover::new();
    let scroll = operations_scroll(&panel());
    popover.set_child(Some(&scroll));
    button.set_popover(Some(&popover));
    header.pack_end(&button);
}

fn operations_scroll(panel: &gtk::Box) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(360)
        .width_request(360)
        .max_content_height(460)
        .propagate_natural_height(true)
        .child(panel)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_progress_reports_stages_and_real_percentages() {
        let reboot = system_progress("Requesting a system reboot").unwrap();
        assert_eq!(reboot.stage, "Restarting system");

        let chunk =
            system_progress("[3/7] Fetching ostree chunk e757b8ce14e9c4f9b92 (2.6 MB)...done")
                .unwrap();
        assert_eq!(chunk.stage, "Downloading system update");
        assert_eq!(chunk.item, Some((3, 7)));
        assert_eq!(chunk.percent, Some(42));
        assert!(system_progress("[3/7] Fetching ostree chunk abc (2.6 MB)...").is_none());

        let mut tracker = ProgressTracker::default();
        let total = describe_progress_with_tracker(
            "ostree chunk layers needed: 7 (356.6 MB)",
            &mut tracker,
        )
        .unwrap();
        assert_eq!(total.stage, "Downloading system update");
        assert_eq!(total.downloaded, Some(0));
        assert_eq!(total.download_total, Some(356_600_000));
        let first = describe_progress_with_tracker(
            "[1/7] Fetching ostree chunk abc (25.2 MB)...done",
            &mut tracker,
        )
        .unwrap();
        assert_eq!(first.item, Some((1, 7)));
        assert_eq!(first.downloaded, Some(25_200_000));
        assert_eq!(first.percent, Some(7));
        let second = describe_progress_with_tracker(
            "[2/7] Fetching ostree chunk def (19.3 MB)...done",
            &mut tracker,
        )
        .unwrap();
        assert_eq!(second.downloaded, Some(44_500_000));

        let checking = describe_progress("Checking for system updates").unwrap();
        assert_eq!(checking.stage, "Checking for system updates");
        assert_eq!(checking.percent, None);
        let staging = describe_progress("Staging the system update").unwrap();
        assert_eq!(staging.stage, "Staging the system update");
        assert_eq!(staging.percent, None);
        let installing = describe_progress("Percentage:\t42").unwrap();
        assert_eq!(installing.stage, "Installing system updates");
        assert_eq!(installing.percent, Some(42));
        assert_eq!(describe_progress("Percentage: 101").unwrap().percent, None);

        // rpm-ostree prints live transfer totals on a single terminal line.
        let receiving =
            describe_progress("Receiving delta parts: 5/10 8.6 MB/s 1.2 GB/2.4 GB").unwrap();
        assert_eq!(receiving.stage, "Downloading system update");
        assert_eq!(receiving.downloaded, Some(1_200_000_000));
        assert_eq!(receiving.download_total, Some(2_400_000_000));
        assert_eq!(receiving.percent, Some(50));

        // Object receiving can report a useful percentage without byte totals.
        let objects = describe_progress("Receiving objects: 30% (3/10) 50 MB/s 440 MB").unwrap();
        assert_eq!(objects.stage, "Downloading system update");
        assert_eq!(objects.percent, Some(30));
        assert_eq!(objects.downloaded, Some(440_000_000));
        assert_eq!(objects.download_total, None);

        let writing = describe_progress("Writing objects: 30% (3/10)").unwrap();
        assert_eq!(writing.stage, "Staging the system update");
        assert_eq!(writing.percent, Some(30));
        assert_eq!(
            transfer_sizes("Downloaded 1.5 GiB of 2 GiB"),
            (Some(1_610_612_736), Some(2_147_483_648))
        );
        assert_eq!(describe_progress("Downloading unrelated data: 12 GB"), None);
    }

    #[test]
    fn running_card_shows_download_size_in_gigabytes() {
        crate::with_gtk_test(|| {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let running = RunningCard::new(&card, "Updating the system");
            let mut progress =
                system_progress("Receiving delta parts: 5/10 8 MB/s 1.2 GB/2.4 GB").unwrap();
            progress.item = Some((1, 1));
            running.update(progress);

            assert_eq!(running.stage.text(), tr("Downloading system update"));
            assert!(running.measurement.is_visible());
            let downloaded = glib::format_size(1_200_000_000);
            let total = glib::format_size(2_400_000_000);
            assert!(running.measurement.text().contains(downloaded.as_str()));
            assert!(running.measurement.text().contains(total.as_str()));
            assert!(running.measurement.text().contains("50%"));
        });
    }

    #[test]
    fn background_system_update_is_visible_only_while_the_worker_holds_its_lock() {
        let root =
            std::env::temp_dir().join(format!("packlift-system-progress-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let lock = open_system_progress_lock(&root).unwrap();
        assert_eq!(read_background_system_progress(&root), None);
        FileExt::try_lock_exclusive(&lock).unwrap();
        assert_eq!(
            read_background_system_progress(&root),
            Some(Progress::PREPARING)
        );
        fs::write(root.join("system-update.progress"), "Percentage: 42").unwrap();
        let progress = read_background_system_progress(&root).unwrap();
        assert_eq!(progress.percent, Some(42));
        crate::with_gtk_test(move || {
            BACKGROUND_SYSTEM_PROGRESS.with(|state| state.set(Some(progress)));
            let operations = panel();
            assert!(operations.first_child().unwrap().is_visible());
            assert!(active_count() > 0);
            BACKGROUND_SYSTEM_PROGRESS.with(|state| state.set(None));
            notify();
            assert!(!operations.first_child().unwrap().is_visible());
        });
        drop(lock);
        assert_eq!(read_background_system_progress(&root), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn long_operation_titles_wrap_at_word_boundaries_in_a_wide_panel() {
        crate::with_gtk_test(|| {
            let title = operation_title_label("Removing from your library · Hydra");
            assert_eq!(title.wrap_mode(), gtk::pango::WrapMode::Word);
            assert!(title.hexpands());

            let scroll = operations_scroll(&gtk::Box::new(gtk::Orientation::Vertical, 8));
            assert_eq!(scroll.min_content_width(), 360);
            assert_eq!(scroll.width_request(), 360);
        });
    }
}
