use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use adw::prelude::*;
use fs2::FileExt;
use packlift::{
    core::{PackliftError, Result},
    system::{packlift_data_dir, with_cancellation_token, LogHandler},
};

use crate::{home_label, i18n::tr, text_button, updates_ui::Source};

type Task = Box<dyn FnOnce(LogHandler) -> Result<Option<serde_json::Value>> + Send>;
type Complete = Box<dyn FnOnce(Result<Option<serde_json::Value>>)>;
type Changed = Box<dyn Fn()>;

struct Operation {
    id: u64,
    title: String,
    phase: Phase,
    progress: Progress,
    error: String,
    flatpak_items: Vec<UpdateItem>,
    finished_at: Option<i64>,
    is_update: bool,
    cancellation: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(super) struct UpdateItem {
    pub reference: String,
    pub name: String,
    pub previous: String,
    pub target: String,
    pub origin: String,
    pub scope: String,
    pub notes: String,
    pub icon: String,
    pub applied: bool,
}

thread_local! {
    static ITEM_SENDER: RefCell<Option<mpsc::Sender<OperationEvent>>> = const { RefCell::new(None) };
}

pub(super) fn report_items(items: Vec<UpdateItem>) {
    ITEM_SENDER.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.send(OperationEvent::Items(items));
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    static HISTORY_LOADED: Cell<bool> = const { Cell::new(false) };
    static LISTENERS: RefCell<Vec<(glib::WeakRef<gtk::Widget>, Rc<Changed>)>> = const { RefCell::new(Vec::new()) };
    static BACKGROUND_PROGRESS: Cell<[Option<Progress>; 3]> = const { Cell::new([None; 3]) };
    static BACKGROUND_WATCH_STARTED: Cell<bool> = const { Cell::new(false) };
}

const MAX_PERSISTED_UPDATE_HISTORY: usize = 100;

fn is_update_title(title: &str) -> bool {
    [
        tr("Updating system"),
        tr("Updating Flatpaks"),
        tr("Updating AppImages"),
        tr("Automatic system updates"),
        tr("Automatic Flatpak updates"),
        tr("Automatic AppImage updates"),
    ]
    .contains(&title)
}

fn empty_app_check(entry: &Operation) -> bool {
    entry.phase == Phase::Done
        && entry.flatpak_items.is_empty()
        && [
            tr("Automatic Flatpak updates"),
            tr("Automatic AppImage updates"),
            "Automatic Flatpak updates",
            "Automatic AppImage updates",
            "Atualizações automáticas de Flatpak",
            "Atualizações automáticas de AppImage",
        ]
        .contains(&entry.title.as_str())
}

fn completion_summary(entry: &Operation) -> String {
    if entry.flatpak_items.is_empty() {
        return tr("Completed").into();
    }
    let count = entry
        .flatpak_items
        .iter()
        .filter(|item| item.applied)
        .count();
    if count == 0 {
        return tr("No version changes confirmed").into();
    }
    tr("Confirmed updates: {count} of {total}")
        .replace("{count}", &count.to_string())
        .replace("{total}", &entry.flatpak_items.len().to_string())
}

fn operation_history_path() -> PathBuf {
    packlift_data_dir().join("operations-history.json")
}

fn phase_from_history(value: &str) -> Option<Phase> {
    match value {
        "completed" => Some(Phase::Done),
        "failed" => Some(Phase::Failed),
        "canceled" => Some(Phase::Canceled),
        _ => None,
    }
}

fn load_update_history_at(path: &Path) -> Vec<Operation> {
    let persisted = fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str::<Vec<serde_json::Value>>(&contents).ok())
        .unwrap_or_default();
    persisted
        .into_iter()
        .rev()
        .filter_map(|entry| {
            Some(Operation {
                id: 0,
                title: entry["title"].as_str()?.to_owned(),
                phase: phase_from_history(entry["phase"].as_str()?)?,
                progress: Progress::PREPARING,
                error: entry["error"].as_str().unwrap_or_default().to_owned(),
                flatpak_items: flatpak_items_from_history(&entry["flatpak_items"]),
                finished_at: entry["finished_at"].as_i64(),
                is_update: entry["update"]
                    .as_bool()
                    .unwrap_or_else(|| entry["title"].as_str().is_some_and(is_update_title)),
                cancellation: Arc::new(AtomicBool::new(false)),
            })
        })
        .collect()
}

fn ensure_history_loaded() {
    if HISTORY_LOADED.with(Cell::get) {
        return;
    }
    let mut loaded = load_update_history_at(&operation_history_path());
    HISTORY.with_borrow_mut(|history| {
        let first_id = history.iter().map(|entry| entry.id).max().unwrap_or(0) + 1;
        for (index, entry) in loaded.iter_mut().enumerate() {
            entry.id = first_id + index as u64;
        }
        history.extend(loaded.iter().map(|entry| Operation {
            id: entry.id,
            title: entry.title.clone(),
            phase: entry.phase,
            progress: entry.progress,
            error: entry.error.clone(),
            flatpak_items: entry.flatpak_items.clone(),
            finished_at: entry.finished_at,
            is_update: entry.is_update,
            cancellation: Arc::new(AtomicBool::new(false)),
        }));
    });
    if let Some(next) = loaded.iter().map(|entry| entry.id + 1).max() {
        NEXT.with(|next_id| next_id.set(next_id.get().max(next)));
    }
    HISTORY_LOADED.with(|loaded| loaded.set(true));
}

fn persist_update_history_at(path: &Path, operations: &[Operation]) -> std::io::Result<()> {
    let entries = operations
        .iter()
        .filter(|entry| {
            entry.is_update && matches!(entry.phase, Phase::Done | Phase::Failed | Phase::Canceled)
        })
        .rev()
        .take(MAX_PERSISTED_UPDATE_HISTORY)
        .map(|entry| {
            serde_json::json!({
                "title": entry.title,
                "phase": match entry.phase {
                    Phase::Done => "completed",
                    Phase::Failed => "failed",
                    Phase::Canceled => "canceled",
                    Phase::Queued | Phase::Running => unreachable!(),
                },
                "error": entry.error,
                "flatpak_items": entry.flatpak_items,
                "finished_at": entry.finished_at,
                "update": entry.is_update,
            })
        })
        .collect::<Vec<_>>();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("json.tmp");
    let contents = serde_json::to_vec_pretty(&entries).map_err(std::io::Error::other)?;
    fs::write(&temporary, contents)?;
    fs::rename(temporary, path)
}

fn persist_update_history() {
    let _ = HISTORY
        .with_borrow(|history| persist_update_history_at(&operation_history_path(), history));
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or_default()
}

const SOURCES: [Source; 3] = [Source::System, Source::Flatpaks, Source::AppImages];

fn progress_path(data: &Path, source: Source) -> PathBuf {
    data.join(match source {
        Source::System => "system-update.progress",
        Source::Flatpaks => "flatpak-update.progress",
        Source::AppImages => "appimage-update.progress",
    })
}

pub(super) fn publish_background_update<T>(
    source: Source,
    log: LogHandler,
    task: impl FnOnce(LogHandler) -> Result<T>,
) -> Result<T> {
    let data = packlift_data_dir();
    fs::create_dir_all(&data)?;
    let path = progress_path(&data, source);
    let lock = open_progress_lock(&path)?;
    FileExt::try_lock_exclusive(&lock)?;
    let _ = fs::remove_file(&path);
    let tracker = Mutex::new(ProgressTracker::default());
    task(Arc::new(move |line| {
        log(line);
        if let Ok(mut tracker) = tracker.lock() {
            if let Some(progress) = describe_progress_with_tracker(line, &mut tracker) {
                let temporary = path.with_extension("tmp");
                let snapshot = serde_json::json!([
                    line,
                    progress.item,
                    progress.percent,
                    progress.downloaded,
                    progress.download_total
                ]);
                if fs::write(&temporary, snapshot.to_string()).is_ok() {
                    let _ = fs::rename(temporary, &path);
                }
            }
        }
    }))
}

fn open_progress_lock(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))
}

fn progress_snapshot(text: &str) -> Option<Progress> {
    type Snapshot = (
        String,
        Option<(u32, u32)>,
        Option<u8>,
        Option<u64>,
        Option<u64>,
    );
    let Ok((line, item, percent, downloaded, download_total)) =
        serde_json::from_str::<Snapshot>(text)
    else {
        return describe_progress(text);
    };
    let stage = describe_progress_with_tracker(&line, &mut ProgressTracker::default())?;
    Some(Progress {
        item,
        percent,
        downloaded,
        download_total,
        ..stage
    })
}

fn read_background_progress(data: &Path, source: Source) -> Option<Progress> {
    let path = progress_path(data, source);
    let lock = fs::File::open(path.with_extension("lock")).ok()?;
    if FileExt::try_lock_shared(&lock).err()?.kind() != std::io::ErrorKind::WouldBlock {
        return None;
    }
    let progress = fs::read_to_string(path)
        .ok()
        .and_then(|line| progress_snapshot(&line));
    Some(progress.unwrap_or(Progress::PREPARING))
}

pub(super) fn background_running(source: Source) -> bool {
    BACKGROUND_PROGRESS.with(|state| state.get()[source as usize].is_some())
}

pub(super) fn watch_background_updates() {
    if BACKGROUND_WATCH_STARTED.with(|started| started.replace(true)) {
        return;
    }
    let data = packlift_data_dir();
    let refresh = move || {
        let progress = SOURCES.map(|source| read_background_progress(&data, source));
        if BACKGROUND_PROGRESS.with(|state| state.replace(progress) != progress) {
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
    let should_persist = HISTORY.with_borrow_mut(|history| {
        if let Some(entry) = history.iter_mut().find(|entry| entry.id == id) {
            action(entry);
            // A background check without a transaction is already shown as
            // "Last checked" on the Updates page. Keep failures and real changes.
            if empty_app_check(entry) {
                history.retain(|operation| operation.id != id);
                return false;
            }
            entry.is_update && matches!(entry.phase, Phase::Done | Phase::Failed | Phase::Canceled)
        } else {
            false
        }
    });
    if should_persist {
        persist_update_history();
    }
    notify();
}

pub(super) fn submit(
    app: &gtk::Application,
    title: &str,
    task: impl FnOnce(LogHandler) -> Result<Option<serde_json::Value>> + Send + 'static,
    completed: impl FnOnce(Result<Option<serde_json::Value>>) + 'static,
    released: impl FnOnce() + 'static,
) -> u64 {
    ensure_history_loaded();
    let id = NEXT.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    let hold = app.hold();
    HISTORY.with_borrow_mut(|history| {
        history.retain(|entry| {
            entry.id.saturating_add(30) >= id
                || entry.is_update
                || matches!(entry.phase, Phase::Queued | Phase::Running)
        });
        history.push(Operation {
            id,
            title: title.to_owned(),
            phase: Phase::Queued,
            progress: Progress::PREPARING,
            error: String::new(),
            flatpak_items: Vec::new(),
            finished_at: None,
            is_update: is_update_title(title),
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
        ITEM_SENDER.replace(Some(sender.clone()));
        let result = with_cancellation_token(cancellation, || {
            task(Arc::new(move |line| {
                let progress = progress_tracker
                    .lock()
                    .ok()
                    .and_then(|mut tracker| describe_progress_with_tracker(line, &mut tracker));
                if let Some(progress) = progress {
                    let _ = sender.send(OperationEvent::Progress(progress));
                }
            }))
        });
        ITEM_SENDER.take();
        result
    });
    let drain = Rc::new(move || {
        for event in receiver.try_iter() {
            let changed = HISTORY.with_borrow(|history| {
                history
                    .iter()
                    .find(|entry| entry.id == id)
                    .is_some_and(|entry| match &event {
                        OperationEvent::Progress(progress) => entry.progress != *progress,
                        OperationEvent::Items(items) => {
                            merge_flatpak_items(&entry.flatpak_items, items) != entry.flatpak_items
                        }
                    })
            });
            if changed {
                phase(id, |entry| match event {
                    OperationEvent::Progress(progress) => entry.progress = progress,
                    OperationEvent::Items(items) => {
                        entry.flatpak_items = merge_flatpak_items(&entry.flatpak_items, &items)
                    }
                });
            }
        }
    });
    let tick = drain.clone();
    let timer = glib::timeout_add_local(Duration::from_millis(160), move || {
        tick();
        glib::ControlFlow::Continue
    });
    glib::MainContext::default().spawn_local(async move {
        let result = worker.await.unwrap_or_else(|_| {
            Err(PackliftError::Message(
                tr("The operation ended unexpectedly.").into(),
            ))
        });
        timer.remove();
        drain();
        phase(id, |entry| match &result {
            Ok(_) => {
                entry.phase = Phase::Done;
                entry.finished_at = Some(now_epoch());
            }
            Err(error) => {
                entry.phase = if error.to_string() == "Operation canceled." {
                    Phase::Canceled
                } else {
                    Phase::Failed
                };
                entry.error = error.to_string();
                entry.finished_at = Some(now_epoch());
            }
        });
        completed(result);
        released();
        ACTIVE.with(|active| active.set(false));
        start_next();
    });
}

enum OperationEvent {
    Progress(Progress),
    Items(Vec<UpdateItem>),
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
    let appimage = line.starts_with("AppImage download:");
    if appimage
        || (line.rsplit_once(" / ").is_some_and(|(row, _)| {
            row.split_whitespace()
                .any(|part| matches!(part, "|" | "/" | "—" | "\\" | "↓"))
        }) && transfer_sizes(line).1.is_some())
    {
        let (downloaded, download_total) = transfer_sizes(line);
        let downloaded = downloaded?;
        let percent = download_total
            .filter(|total| *total > 0 && *total >= downloaded)
            .map(|total| (u128::from(downloaded) * 100 / u128::from(total)) as u8);
        let stage = if appimage {
            Progress::stage(
                "Downloading AppImage",
                "Downloading and replacing the installed file.",
            )
        } else {
            Progress::stage(
                "Downloading Flatpak",
                "Downloading and deploying the app and any required runtimes.",
            )
        };
        return Some(Progress {
            downloaded: Some(downloaded),
            download_total,
            percent,
            ..stage
        });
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
            "Verifying AppImage download",
            "Verifying AppImage download",
            "Checking the package architecture and how it can run on this system.",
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

fn merge_flatpak_items(existing: &[UpdateItem], next: &[UpdateItem]) -> Vec<UpdateItem> {
    let mut items = existing.to_vec();
    for item in next {
        if let Some(previous) = items
            .iter_mut()
            .find(|old| old.reference == item.reference && old.scope == item.scope)
        {
            previous.clone_from(item);
        } else {
            items.push(item.clone());
        }
    }
    items
}

fn flatpak_items_from_history(value: &serde_json::Value) -> Vec<UpdateItem> {
    if let Some(items) = value.as_array() {
        return items
            .iter()
            .filter_map(|item| serde_json::from_value(item.clone()).ok())
            .collect();
    }
    value
        .as_str()
        .unwrap_or_default()
        .split(", ")
        .filter(|reference| !reference.is_empty())
        .map(|reference| UpdateItem {
            reference: reference.to_owned(),
            name: crate::flatpak_app_name(reference),
            ..Default::default()
        })
        .collect()
}

#[derive(Default)]
struct ProgressTracker {
    flatpak_transfer: Option<Progress>,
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
    let mut progress = describe_progress(line)?;
    if progress.stage == "Downloading Flatpak" {
        tracker.flatpak_transfer = Some(progress);
    } else if matches!(
        progress.stage,
        "Installing Flatpak components" | "Updating Flatpak components"
    ) {
        if let Some(transfer) = tracker.flatpak_transfer.take() {
            progress.downloaded = transfer.downloaded;
            progress.download_total = transfer.download_total;
            progress.percent = progress.percent.or(transfer.percent);
        }
    } else {
        tracker.flatpak_transfer = None;
    }
    Some(progress)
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
    ensure_history_loaded();
    let panel = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let cards = SOURCES.map(|source| {
        let background = gtk::Box::new(gtk::Orientation::Vertical, 8);
        background.add_css_class("packlift-update-section");
        let title = source.auto_title();
        background.append(&operation_heading(title));
        let card = RunningCard::new(&background, title);
        panel.append(&background);
        (background.downgrade(), card)
    });
    let list = gtk::Box::new(gtk::Orientation::Vertical, 8);
    panel.append(&list);
    let mut layout = None;
    let mut running = None;
    let weak = list.downgrade();

    let refresh = move || {
        let Some(list) = weak.upgrade() else {
            return;
        };
        let progress = BACKGROUND_PROGRESS.with(Cell::get);
        for ((widget, card), current) in cards.iter().zip(progress) {
            if let Some(widget) = widget.upgrade() {
                widget.set_visible(current.is_some());
                if let Some(current) = current {
                    card.update(current, &[]);
                }
            }
        }
        HISTORY.with_borrow(|history| {
            let active = history
                .iter()
                .filter(|entry| matches!(entry.phase, Phase::Running | Phase::Queued));
            let recent = history.iter().rev().filter(|entry| {
                !matches!(entry.phase, Phase::Running | Phase::Queued) && !empty_app_check(entry)
            });
            let entries = active.chain(recent).collect::<Vec<_>>();
            let next = entries
                .iter()
                .map(|entry| (entry.id, entry.phase, entry.flatpak_items.clone()))
                .collect::<Vec<_>>();
            if layout.as_ref() != Some(&next) {
                running = rebuild(&list, &entries);
                layout = Some(next);
            }
            list.set_visible(progress.iter().all(Option::is_none) || !entries.is_empty());
            if let (Some(widgets), Some(entry)) = (
                &running,
                entries.iter().find(|entry| entry.phase == Phase::Running),
            ) {
                widgets.update(entry.progress, &entry.flatpak_items);
            }
        });
    };
    let refresh = Rc::new(RefCell::new(refresh));
    (refresh.borrow_mut())();
    observe(&panel, move || (refresh.borrow_mut())());
    panel
}

pub(super) fn update_progress(source: Source) -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 7);
    let card = RunningCard::new(&container, source.auto_title());
    let weak = container.downgrade();
    let refresh = move || {
        let Some(container) = weak.upgrade() else {
            return;
        };
        let local = HISTORY.with_borrow(|history| {
            history
                .iter()
                .find(|entry| {
                    entry.phase == Phase::Running
                        && (entry.title == source.auto_title()
                            || entry.title == source.manual_title())
                })
                .map(|entry| entry.progress)
        });
        let progress =
            local.or_else(|| BACKGROUND_PROGRESS.with(|state| state.get()[source as usize]));
        container.set_visible(progress.is_some());
        if let Some(progress) = progress {
            card.update(progress, &[]);
        }
    };
    refresh();
    observe(&container, refresh);
    container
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
            card.update(progress, &entry.flatpak_items);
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
    flatpak_items: gtk::Box,
    rendered_flatpak_items: RefCell<Vec<UpdateItem>>,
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
        let flatpak_items = gtk::Box::new(gtk::Orientation::Vertical, 5);
        flatpak_items.set_visible(false);
        card.append(&flatpak_items);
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
            flatpak_items,
            rendered_flatpak_items: RefCell::new(Vec::new()),
            bar,
        }
    }

    fn update(&self, progress: Progress, apps: &[UpdateItem]) {
        self.stage.set_text(tr(progress.stage));
        self.explanation.set_text(tr(progress.explanation));
        if apps.is_empty() {
            self.flatpak_items.set_visible(false);
        } else {
            if *self.rendered_flatpak_items.borrow() != apps {
                render_update_items(&self.flatpak_items, apps);
                *self.rendered_flatpak_items.borrow_mut() = apps.to_vec();
            }
            self.flatpak_items.set_visible(true);
        }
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
        card.append(&operation_heading(&entry.title));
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
            Phase::Done => {
                card.append(&home_label(&completion_summary(entry), "dim-label"));
                append_finished_at(&card, entry);
                append_flatpak_items(&card, entry);
            }
            Phase::Canceled => {
                card.append(&home_label(tr("Canceled"), "dim-label"));
                append_finished_at(&card, entry);
                append_flatpak_items(&card, entry);
            }
            Phase::Failed => {
                card.append(&home_label(tr("Failed"), "error"));
                append_finished_at(&card, entry);
                append_flatpak_items(&card, entry);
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

fn append_flatpak_items(card: &gtk::Box, entry: &Operation) {
    if entry.flatpak_items.is_empty() {
        return;
    }
    let apps = gtk::Box::new(gtk::Orientation::Vertical, 5);
    render_update_items(&apps, &entry.flatpak_items);
    card.append(&apps);
}

fn runtime_name(reference: &str) -> Option<String> {
    let (id, _, branch) = crate::flatpak_reference_parts(reference)?;
    let label = if id.contains(".Platform.GL.") {
        "OpenGL"
    } else if id.contains(".Platform.codecs") {
        "Codecs"
    } else if reference.starts_with("runtime/") || id.contains(".Platform") || id.contains(".Sdk") {
        "Runtime"
    } else {
        return None;
    };
    Some(format!("{label} · {id} {}", branch.unwrap_or_default()))
}

pub(super) fn render_update_items(container: &gtk::Box, items: &[UpdateItem]) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
    for item in items {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let appimage = item.reference.starts_with("appimage/");
        let runtime = runtime_name(&item.reference);
        let icon = if appimage {
            crate::record_image(
                &serde_json::json!({"name":item.name,"exports":[{"icon": item.icon}]}),
                36,
            )
        } else if runtime.is_some() {
            gtk::Image::from_icon_name(if item.reference.contains(".GL.") {
                "video-display-symbolic"
            } else {
                "application-x-addon-symbolic"
            })
        } else {
            crate::flatpak_app_icon(&item.reference, 36)
                .map(|paintable| gtk::Image::from_paintable(Some(&paintable)))
                .unwrap_or_else(|| crate::store_ui::update_icon(&item.reference, &item.origin))
        };
        icon.set_pixel_size(36);
        row.append(&icon);
        let title = runtime.as_deref().unwrap_or(&item.name);
        let heading = home_label(title, "heading");
        heading.set_hexpand(true);
        if item.previous.is_empty() && item.target.is_empty() && item.notes.is_empty() {
            row.append(&heading);
            container.append(&row);
            continue;
        }
        let identity = gtk::Box::new(gtk::Orientation::Vertical, 3);
        identity.append(&heading);
        let version = |v: &str| {
            if v.is_empty() {
                tr("Unknown").to_owned()
            } else {
                v.to_owned()
            }
        };
        let change = format!("{} → {}", version(&item.previous), version(&item.target));
        let label = if item.applied {
            change
        } else {
            format!("{} · {change}", tr("Target version"))
        };
        identity.append(&home_label(&label, "caption"));
        row.append(&identity);
        if item.notes.is_empty() && (appimage || runtime.is_some() || item.target.is_empty()) {
            container.append(&row);
            continue;
        }
        let expander = gtk::Expander::new(None);
        expander.set_label_widget(Some(&row));
        expander.set_tooltip_text(Some(tr("Release notes")));
        let notes = home_label(&item.notes, "");
        notes.set_selectable(true);
        notes.set_margin_top(8);
        notes.set_margin_bottom(8);
        notes.set_max_width_chars(46);
        expander.set_child(Some(&notes));
        if item.notes.is_empty() {
            let item = item.clone();
            let loaded = Cell::new(false);
            expander.connect_expanded_notify(move |widget| {
                if widget.is_expanded() && !loaded.replace(true) {
                    crate::store_ui::load_update_notes(&item, &notes);
                }
            });
        }
        container.append(&expander);
    }
    container.set_visible(!items.is_empty());
}

fn append_finished_at(card: &gtk::Box, entry: &Operation) {
    let Some(timestamp) = entry.finished_at else {
        return;
    };
    let time = glib::DateTime::from_unix_local(timestamp)
        .ok()
        .and_then(|date| date.format("%x %H:%M").ok())
        .map_or_else(|| timestamp.to_string(), |date| date.to_string());
    card.append(&home_label(
        &tr("Finished: {time}").replace("{time}", &time),
        "caption",
    ));
}

fn operation_heading(title: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    if title == Source::System.auto_title() || title == tr("Updating system") {
        row.append(&crate::updates_ui::distribution_icon(32));
    }
    row.append(&operation_title_label(title));
    row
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
    }) + BACKGROUND_PROGRESS.with(|state| state.get().iter().flatten().count())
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
    fn live_downloads_show_bytes_and_background_totals() {
        let app = describe_progress("AppImage download: 500000000 B/2000000000 B").unwrap();
        assert_eq!(app.percent, Some(25));
        assert_eq!(app.download_total, Some(2_000_000_000));
        assert_eq!(
            describe_progress("AppImage download: 800 B")
                .unwrap()
                .percent,
            None
        );
        let flatpak = describe_progress("1. ↓ org.test.App stable 1.2 GB / 2.4 GB").unwrap();
        assert_eq!(flatpak.downloaded, Some(1_200_000_000));
        assert_eq!(flatpak.percent, Some(50));
        let mut tracker = ProgressTracker::default();
        describe_progress_with_tracker("1. | org.test.App stable 1.2 GB / 2.4 GB", &mut tracker);
        let installing =
            describe_progress_with_tracker("Installing 1/2… ███ 49% 10 MB/s", &mut tracker)
                .unwrap();
        assert_eq!(installing.download_total, Some(2_400_000_000));
        assert_eq!(installing.percent, Some(49));
        let snapshot = progress_snapshot(r#"["Receiving objects:",null,40,400,1000]"#).unwrap();
        assert_eq!(snapshot.downloaded, Some(400));
        assert_eq!(snapshot.percent, Some(40));
    }

    #[test]
    fn update_items_merge_by_reference_and_scope() {
        assert_eq!(
            merge_flatpak_items(
                &[UpdateItem {
                    reference: "org.example.Editor".into(),
                    name: "Editor".into(),
                    ..Default::default()
                }],
                &[
                    UpdateItem {
                        reference: "org.example.Platform".into(),
                        name: "Platform".into(),
                        ..Default::default()
                    },
                    UpdateItem {
                        reference: "org.example.Editor".into(),
                        name: "Editor".into(),
                        ..Default::default()
                    }
                ]
            ),
            vec![
                UpdateItem {
                    reference: "org.example.Editor".into(),
                    name: "Editor".into(),
                    ..Default::default()
                },
                UpdateItem {
                    reference: "org.example.Platform".into(),
                    name: "Platform".into(),
                    ..Default::default()
                }
            ]
        );
    }

    #[test]
    fn checks_do_not_look_like_installs_or_hide_failures() {
        let mut entry = Operation {
            id: 1,
            title: tr("Automatic Flatpak updates").into(),
            phase: Phase::Done,
            progress: Progress::PREPARING,
            error: String::new(),
            flatpak_items: vec![],
            finished_at: Some(1),
            is_update: true,
            cancellation: Arc::new(AtomicBool::new(false)),
        };
        assert!(empty_app_check(&entry));
        entry.phase = Phase::Failed;
        assert!(!empty_app_check(&entry));
        entry.phase = Phase::Done;
        entry.flatpak_items.push(UpdateItem::default());
        assert!(!empty_app_check(&entry));
        assert_eq!(
            completion_summary(&entry),
            tr("No version changes confirmed")
        );
        entry.flatpak_items[0].applied = true;
        assert!(completion_summary(&entry).contains('1'));
    }

    #[test]
    fn update_history_is_persisted_with_status_timestamp_and_flatpak_names() {
        let folder = std::env::temp_dir().join(format!(
            "packlift-operation-history-{}-{}",
            std::process::id(),
            now_epoch()
        ));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("history.json");
        let operations = [Operation {
            id: 1,
            title: tr("Updating Flatpaks").to_owned(),
            phase: Phase::Done,
            progress: Progress::PREPARING,
            error: String::new(),
            flatpak_items: vec![
                UpdateItem {
                    reference: "org.example.Editor/x86_64/stable".into(),
                    name: "Text Editor".into(),
                    ..Default::default()
                },
                UpdateItem {
                    reference: "org.example.Player/x86_64/stable".into(),
                    name: "Music Player".into(),
                    ..Default::default()
                },
            ],
            finished_at: Some(1_800_000_000),
            is_update: true,
            cancellation: Arc::new(AtomicBool::new(false)),
        }];
        persist_update_history_at(&path, &operations).unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored[0]["phase"], "completed");
        assert_eq!(stored[0]["finished_at"], 1_800_000_000_i64);
        assert_eq!(stored[0]["flatpak_items"][0]["name"], "Text Editor");
        let restored = load_update_history_at(&path);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].title, tr("Updating Flatpaks"));
        assert_eq!(restored[0].phase, Phase::Done);
        assert_eq!(restored[0].flatpak_items, operations[0].flatpak_items);
        assert_eq!(restored[0].finished_at, Some(1_800_000_000));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn old_flatpak_history_strings_are_upgraded_to_individual_entries() {
        let old_value = serde_json::json!("org.example.Editor, org.example.Player");
        let items = flatpak_items_from_history(&old_value);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].reference, "org.example.Editor");
        assert_eq!(items[1].reference, "org.example.Player");
        assert!(!items[0].name.is_empty());
    }

    #[test]
    fn completed_appimage_keeps_its_notes_and_replaces_the_pending_version() {
        crate::with_gtk_test(|| {
            let pending = UpdateItem {
                reference: "appimage/123".into(),
                name: "Editor".into(),
                previous: "1.0".into(),
                target: "2.0".into(),
                notes: "New tools".into(),
                ..Default::default()
            };
            let applied = UpdateItem {
                applied: true,
                ..pending.clone()
            };
            let items = merge_flatpak_items(&[pending], &[applied]);
            assert_eq!(items.len(), 1);
            let restored = flatpak_items_from_history(&serde_json::json!(items));
            assert_eq!(restored, items);
            let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
            render_update_items(&container, &restored);
            let expander = container
                .first_child()
                .and_downcast::<gtk::Expander>()
                .unwrap();
            let row = expander.label_widget().unwrap();
            assert!(row.first_child().unwrap().is::<gtk::Image>());
            assert_eq!(
                row.last_child()
                    .unwrap()
                    .last_child()
                    .and_downcast::<gtk::Label>()
                    .unwrap()
                    .label(),
                "1.0 → 2.0"
            );
            expander.set_expanded(true);
            assert_eq!(
                expander
                    .child()
                    .and_downcast::<gtk::Label>()
                    .unwrap()
                    .label(),
                "New tools"
            );
            assert!(
                runtime_name("org.freedesktop.Platform.GL.default/x86_64/24.08")
                    .unwrap()
                    .contains("OpenGL")
            );
        });
    }

    #[test]
    fn operations_render_each_flatpak_with_its_own_icon_and_name() {
        crate::with_gtk_test(|| {
            let container = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let items = vec![
                UpdateItem {
                    reference: "org.example.Editor/x86_64/stable".into(),
                    name: "Text Editor".into(),
                    ..Default::default()
                },
                UpdateItem {
                    reference: "org.example.Player/x86_64/stable".into(),
                    name: "Music Player".into(),
                    ..Default::default()
                },
            ];
            render_update_items(&container, &items);
            assert!(container.first_child().unwrap().next_sibling().is_some());
            let first_row = container
                .first_child()
                .unwrap()
                .downcast::<gtk::Box>()
                .unwrap();
            assert!(first_row.first_child().unwrap().is::<gtk::Image>());
            assert_eq!(
                first_row
                    .last_child()
                    .unwrap()
                    .downcast::<gtk::Label>()
                    .unwrap()
                    .text(),
                "Text Editor"
            );
            let second_row = first_row
                .next_sibling()
                .unwrap()
                .downcast::<gtk::Box>()
                .unwrap();
            assert!(second_row.first_child().unwrap().is::<gtk::Image>());
            assert_eq!(
                second_row
                    .last_child()
                    .unwrap()
                    .downcast::<gtk::Label>()
                    .unwrap()
                    .text(),
                "Music Player"
            );
        });
    }

    #[test]
    fn running_card_shows_download_size_in_gigabytes() {
        crate::with_gtk_test(|| {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let running = RunningCard::new(&card, "Updating the system");
            let mut progress =
                system_progress("Receiving delta parts: 5/10 8 MB/s 1.2 GB/2.4 GB").unwrap();
            progress.item = Some((1, 1));
            running.update(progress, &[]);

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
    fn automatic_system_updates_have_a_distribution_icon() {
        crate::with_gtk_test(|| {
            let heading = operation_heading(Source::System.auto_title());
            let image = heading
                .first_child()
                .unwrap()
                .downcast::<gtk::Image>()
                .unwrap();
            assert_eq!(image.pixel_size(), 32);
            assert!(image.icon_name().is_some());
        });
    }

    #[test]
    fn background_system_update_is_visible_only_while_the_worker_holds_its_lock() {
        let root =
            std::env::temp_dir().join(format!("packlift-system-progress-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let lock = open_progress_lock(&progress_path(&root, Source::System)).unwrap();
        assert_eq!(read_background_progress(&root, Source::System), None);
        FileExt::try_lock_exclusive(&lock).unwrap();
        assert_eq!(
            read_background_progress(&root, Source::System),
            Some(Progress::PREPARING)
        );
        fs::write(root.join("system-update.progress"), "Percentage: 42").unwrap();
        let progress = read_background_progress(&root, Source::System).unwrap();
        assert_eq!(progress.percent, Some(42));
        crate::with_gtk_test(move || {
            BACKGROUND_PROGRESS.with(|state| state.set([Some(progress), None, None]));
            let inline = update_progress(Source::System);
            assert!(inline.is_visible());
            let operations = panel();
            assert!(operations.first_child().unwrap().is_visible());
            assert!(active_count() > 0);
            BACKGROUND_PROGRESS.with(|state| state.set([None; 3]));
            notify();
            assert!(!operations.first_child().unwrap().is_visible());
            assert!(!inline.is_visible());
        });
        drop(lock);
        assert_eq!(read_background_progress(&root, Source::System), None);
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
