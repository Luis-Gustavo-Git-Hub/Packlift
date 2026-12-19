use std::{
    collections::{BTreeSet, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

#[cfg(feature = "gui")]
use gio::prelude::NetworkMonitorExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    core::{PackliftError, Result},
    distributions::{self, Distribution},
    system::{host_access_available, operation, Runner},
};

const FLATHUB_REPO: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";
const FLATHUB_API: &str = "https://flathub.org/api/v2";
const PAGE_SIZE: usize = 24;
const SUGGESTION_LIMIT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    User,
    System,
}

impl Destination {
    pub fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }
}

#[derive(Clone)]
pub struct Remote {
    pub name: String,
    pub title: String,
    pub url: String,
    pub destination: Destination,
    pub flathub: bool,
    pub distribution: Option<Distribution>,
}

impl Remote {
    pub fn label(&self) -> String {
        if self.name.is_empty() || self.name.eq_ignore_ascii_case(&self.title) {
            self.title.clone()
        } else {
            format!("{} · {}", self.name, self.title)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum CatalogIcon {
    Flathub(Option<String>),
    AppStream(PathBuf),
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct CatalogApp {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub reference: String,
    pub icon: Option<CatalogIcon>,
}

#[derive(Clone)]
pub struct CatalogPage {
    pub apps: Vec<CatalogApp>,
    pub has_next: bool,
}

pub struct StorePage {
    pub apps: Vec<(Remote, CatalogApp)>,
    pub has_next: bool,
}

#[derive(Clone, Default)]
pub struct AppDetails {
    pub developer: String,
    pub license: String,
    pub description: String,
    pub releases: Vec<Release>,
    pub screenshots: Vec<Screenshot>,
    pub links: Vec<(&'static str, String)>,
    pub category: Option<String>,
    pub free_software: Option<bool>,
    pub adaptive: Option<bool>,
    pub age: Option<u64>,
}

#[derive(Clone)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub date: Option<String>,
    pub timestamp: Option<i64>,
}

#[derive(Clone)]
pub struct Screenshot {
    pub url: String,
    pub large_url: String,
    pub caption: String,
    pub aspect_ratio: Option<f64>,
}

impl Screenshot {
    fn from_sizes(
        sizes: impl Iterator<Item = (u64, u64, String)>,
        caption: String,
    ) -> Option<Self> {
        let sizes: Vec<_> = sizes.collect();
        let nearest = |target| {
            sizes
                .iter()
                .min_by_key(|(width, _, _)| width.abs_diff(target))
        };
        let (width, height, url) = nearest(1100)?;
        Some(Self {
            url: url.clone(),
            large_url: nearest(1920)?.2.clone(),
            caption,
            aspect_ratio: (*width > 0 && *height > 0).then(|| *width as f64 / *height as f64),
        })
    }
}

pub fn remotes(runner: &Runner, destination: Destination) -> Result<Vec<Remote>> {
    if !host_access_available() {
        return Err(PackliftError::HostAccessRequired);
    }
    let mut remotes = configured_remotes(runner, destination, false)?;
    if !remotes.iter().any(|remote| remote.flathub) {
        remotes.push(flathub_remote(destination));
    }
    remotes.sort_by_cached_key(|remote| (!remote.flathub, remote.title.to_lowercase()));
    Ok(remotes)
}

#[derive(Clone, Copy)]
pub enum AddonCategory {
    Codecs,
    Fonts,
    Drivers,
    Input,
    Languages,
}

impl AddonCategory {
    fn matches(self, id: &str) -> bool {
        let id = id.to_ascii_lowercase();
        let parts = id.split('.').collect::<Vec<_>>();
        let has = |keys: &[&str]| parts.iter().any(|part| keys.contains(part));
        match self {
            Self::Codecs => has(&[
                "ffmpeg",
                "ffmpeg-full",
                "codecs",
                "codecs-extra",
                "openh264",
                "gstreamer",
            ]),
            Self::Fonts => has(&["font", "fonts"]),
            Self::Drivers => {
                id.starts_with("org.freedesktop.platform.")
                    && has(&["gl", "gl32", "vaapi", "vulkanlayer"])
            }
            Self::Input => has(&["ibus", "fcitx", "fcitx5", "ime", "inputmethod"]),
            Self::Languages => id.ends_with(".locale"),
        }
    }
}

#[derive(Clone)]
pub struct Addon {
    pub remote: Remote,
    pub reference: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
}

pub fn addons(runner: &Runner, category: AddonCategory) -> Result<(Vec<Addon>, bool)> {
    let mut results = Vec::new();
    let mut partial = false;
    for destination in [Destination::User, Destination::System] {
        let scope = destination.flag();
        let remotes = match configured_remotes(runner, destination, false) {
            Ok(remotes) => remotes,
            Err(_) => {
                partial = true;
                continue;
            }
        };
        if remotes.is_empty() {
            continue;
        }
        let installed = runner.capture(
            &[
                "flatpak".into(),
                "list".into(),
                scope.into(),
                "--all".into(),
                "--columns=ref".into(),
            ],
            false,
        );
        let installed = match installed {
            Ok(installed) => installed,
            Err(_) => {
                partial = true;
                continue;
            }
        };
        let installed: HashSet<_> = installed
            .lines()
            .map(|reference| {
                reference
                    .trim()
                    .strip_prefix("runtime/")
                    .unwrap_or(reference.trim())
            })
            .collect();
        let parents: HashSet<_> = installed
            .iter()
            .map(|reference| reference.trim_start_matches("app/"))
            .collect();
        let mut seen = BTreeSet::new();
        for batch in remotes.chunks(4) {
            let outputs = std::thread::scope(|workers| {
                let jobs: Vec<_> = batch
                    .iter()
                    .map(|remote| {
                        let runner = runner.clone();
                        let remote = remote.clone();
                        workers.spawn(move || {
                            let output = runner.capture(
                                &[
                                    "flatpak".into(),
                                    "remote-ls".into(),
                                    scope.into(),
                                    "--runtime".into(),
                                    "--all".into(),
                                    "--columns=ref,name,description".into(),
                                    "--".into(),
                                    remote.name.clone(),
                                ],
                                false,
                            );
                            (remote, output)
                        })
                    })
                    .collect();
                jobs.into_iter().map(|job| job.join()).collect::<Vec<_>>()
            });
            for output in outputs {
                let (remote, output) = match output {
                    Ok(result) => result,
                    Err(_) => {
                        partial = true;
                        continue;
                    }
                };
                let Ok(output) = output else {
                    partial = true;
                    continue;
                };
                results.extend(output.lines().filter_map(|line| {
                    let mut fields = line.splitn(3, '\t');
                    let reference = fields.next()?.strip_prefix("runtime/")?;
                    let mut components = reference.split('/');
                    let id = components.next()?;
                    let arch = components.next()?;
                    let branch = components.next()?;
                    if !valid_app_id(id)
                        || !valid_path_component(arch)
                        || !valid_path_component(branch)
                        || components.next().is_some()
                        || !category.matches(id)
                    {
                        return None;
                    }
                    let present = installed.contains(reference);
                    if matches!(category, AddonCategory::Languages) && !present {
                        let base = id.strip_suffix(".Locale")?;
                        if !parents.contains(format!("{base}/{arch}/{branch}").as_str()) {
                            return None;
                        }
                    }
                    if !seen.insert(reference.to_owned()) {
                        return None;
                    }
                    let name = fields
                        .next()
                        .filter(|name| !name.is_empty() && *name != "-")
                        .unwrap_or(id);
                    Some(Addon {
                        remote: remote.clone(),
                        reference: format!("runtime/{reference}"),
                        name: name.into(),
                        description: fields
                            .next()
                            .filter(|description| *description != "-")
                            .unwrap_or("")
                            .into(),
                        installed: present,
                    })
                }));
            }
        }
    }
    results.sort_by_cached_key(|addon| (addon.name.to_lowercase(), addon.reference.clone()));
    Ok((results, partial))
}

pub fn install_addon(runner: &Runner, addon: &Addon) -> Result<()> {
    let _operation = operation(&runner.data)?;
    runner.write("Preparing Flatpak installation");
    if !configured_remotes(runner, addon.remote.destination, false)?
        .iter()
        .any(|remote| remote.name == addon.remote.name && remote.url == addon.remote.url)
    {
        return Err(PackliftError::Message(
            "The selected Flatpak repository changed. Open the store again.".into(),
        ));
    }
    runner.run_flatpak_transaction(&[
        "flatpak".into(),
        "install".into(),
        addon.remote.destination.flag().into(),
        "--runtime".into(),
        "--assumeyes".into(),
        "--".into(),
        addon.remote.name.clone(),
        addon.reference.clone(),
    ])?;
    Ok(())
}

pub fn flathub_remote(destination: Destination) -> Remote {
    Remote {
        name: String::new(),
        title: "Flathub".into(),
        url: FLATHUB_REPO.into(),
        destination,
        flathub: true,
        distribution: None,
    }
}

pub fn catalog_remotes(runner: &Runner, destination: Destination) -> Result<Vec<Remote>> {
    if !host_access_available() {
        return Err(PackliftError::HostAccessRequired);
    }
    let remotes =
        remotes(runner, destination).unwrap_or_else(|_| vec![flathub_remote(destination)]);
    Ok(remotes)
}

pub struct CatalogSearch {
    query: String,
    remotes: Vec<Remote>,
    remote_page: usize,
    apps: Vec<(Remote, CatalogApp)>,
    seen: HashSet<String>,
    excluded: BTreeSet<String>,
}

impl CatalogSearch {
    pub fn new(mut remotes: Vec<Remote>, query: String) -> Self {
        if !query.trim().is_empty() {
            remotes.extend([Distribution::Fedora.remote(), Distribution::Ubuntu.remote()]);
        }
        Self {
            query,
            remotes,
            remote_page: 1,
            apps: Vec::new(),
            seen: HashSet::new(),
            excluded: BTreeSet::new(),
        }
    }

    pub fn is_explore(&self) -> bool {
        self.query.is_empty()
    }

    pub fn exclude_installed(&mut self, installed: &BTreeSet<String>) {
        if self.is_explore() {
            self.excluded = installed.clone();
        }
    }

    pub fn add_remotes(&mut self, remotes: &[Remote]) {
        for remote in remotes {
            if !self.remotes.iter().any(|current| {
                current.destination == remote.destination
                    && current.name == remote.name
                    && current.url == remote.url
            }) {
                self.remotes.push(remote.clone());
            }
        }
    }

    pub fn page(&mut self, runner: &Runner, page: usize) -> Result<StorePage> {
        self.fill_page(page, |remotes, query, remote_page| {
            thread::scope(|workers| {
                let handles: Vec<_> = remotes
                    .iter()
                    .map(|remote| workers.spawn(move || search(runner, remote, query, remote_page)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
                    .collect()
            })
        })
    }

    fn fill_page(
        &mut self,
        page: usize,
        mut fetch: impl FnMut(&[Remote], &str, usize) -> Vec<Result<CatalogPage>>,
    ) -> Result<StorePage> {
        let page = page.max(1);
        let featured = usize::from(self.is_explore());
        let start = (page - 1) * PAGE_SIZE + if page > 1 { featured } else { 0 };
        let end = page * PAGE_SIZE + featured;
        let first_request = self.remote_page == 1;

        while !self.remotes.is_empty()
            && self
                .apps
                .iter()
                .filter(|(_, app)| !self.excluded.contains(&app.id))
                .count()
                <= end
        {
            let results = fetch(&self.remotes, &self.query, self.remote_page);
            let mut remaining = Vec::new();
            let mut first_error = None;
            let mut loaded = false;
            for (remote, result) in self.remotes.iter().zip(results) {
                match result {
                    Ok(results) => {
                        loaded = true;
                        if results.has_next {
                            remaining.push(remote.clone());
                        }
                        self.apps.extend(results.apps.into_iter().filter_map(|app| {
                            self.seen
                                .insert(app.id.trim_end_matches(".desktop").to_ascii_lowercase())
                                .then(|| (remote.clone(), app))
                        }));
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            if !loaded {
                if let Some(error) = first_error {
                    // A buffered page is still usable when the lookahead fails.
                    if self
                        .apps
                        .iter()
                        .filter(|(_, app)| !self.excluded.contains(&app.id))
                        .count()
                        <= start
                    {
                        return Err(error);
                    }
                    break;
                }
            }
            self.remotes = remaining;
            self.remote_page += 1;
        }
        if !self.is_explore() && page == 1 && first_request {
            let query = self.query.to_lowercase();
            let first_new = if page == 1 { 0 } else { start };
            if let Some(apps) = self.apps.get_mut(first_new..) {
                apps.sort_by_cached_key(|(_, app)| search_rank(app, &query));
            }
        }
        let mut visible = self
            .apps
            .iter()
            .filter(|(_, app)| !self.excluded.contains(&app.id))
            .skip(start);
        Ok(StorePage {
            apps: visible.by_ref().take(end - start).cloned().collect(),
            has_next: visible.next().is_some() || !self.remotes.is_empty(),
        })
    }
}

pub fn install_choices(
    runner: &Runner,
    source: &Remote,
    app: &CatalogApp,
    destination: Destination,
) -> Vec<(Remote, CatalogApp)> {
    let mut remotes = remotes(runner, destination).unwrap_or_default();
    if source.distribution.is_none()
        && source.destination == destination
        && !remotes
            .iter()
            .any(|remote| remote.name == source.name && remote.url == source.url)
    {
        remotes.insert(0, source.clone());
    }
    remotes.sort_by_key(|remote| !(remote.url == source.url && remote.name == source.name));
    let distro_choices = if destination == Destination::User {
        distributions::choices(&app.id)
    } else {
        Vec::new()
    };
    if !valid_app_id(&app.id) {
        return distro_choices;
    }
    remotes
        .into_iter()
        .filter_map(|remote| {
            let same_source = remote.destination == source.destination
                && remote.name == source.name
                && remote.url == source.url;
            let reference = if same_source && !remote.flathub {
                app.reference.clone()
            } else if remote.flathub && remote.name.is_empty() {
                if !source.flathub {
                    let metadata =
                        fetch(runner, &format!("{FLATHUB_API}/appstream/{}", app.id), None).ok()?;
                    let metadata: Value = serde_json::from_slice(&metadata).ok()?;
                    if metadata["id"] != app.id {
                        return None;
                    }
                }
                app.id.clone()
            } else {
                let output = runner
                    .capture(
                        &[
                            "flatpak".into(),
                            "remote-info".into(),
                            destination.flag().into(),
                            "--app".into(),
                            "--show-ref".into(),
                            "--".into(),
                            remote.name.clone(),
                            app.id.clone(),
                        ],
                        false,
                    )
                    .ok()?;
                let reference = output.trim();
                let mut parts = reference.split('/');
                if parts.next() != Some("app")
                    || parts.next() != Some(app.id.as_str())
                    || !parts.next().is_some_and(valid_path_component)
                    || !parts.next().is_some_and(valid_path_component)
                    || parts.next().is_some()
                {
                    return None;
                }
                reference.into()
            };
            Some((
                remote,
                CatalogApp {
                    reference,
                    ..app.clone()
                },
            ))
        })
        .chain(distro_choices)
        .collect()
}

fn configured_remotes(
    runner: &Runner,
    destination: Destination,
    include_disabled: bool,
) -> Result<Vec<Remote>> {
    let mut args = vec![
        "flatpak".into(),
        "remotes".into(),
        destination.flag().into(),
        "--columns=name,url,title".into(),
    ];
    if include_disabled {
        args.push("--show-disabled".into());
    }
    let output = match runner.capture(&args, false) {
        Ok(output) => output,
        Err(error) if destination == Destination::System => {
            if let Some(root) = system_installation_path(runner)? {
                let check = runner.run(
                    &[
                        "test".into(),
                        "-d".into(),
                        root.join("repo").to_string_lossy().into_owned(),
                    ],
                    false,
                    true,
                    false,
                )?;
                if !check.status.success() {
                    return Ok(Vec::new());
                }
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    Ok(output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let name = fields.next().filter(|name| !name.is_empty())?;
            let url = fields.next()?;
            let title = fields
                .next()
                .filter(|title| !title.is_empty() && *title != "-")
                .unwrap_or(name);
            let flathub = matches!(
                url.trim_end_matches('/'),
                "https://dl.flathub.org/repo" | "https://flathub.org/repo"
            );
            Some(Remote {
                name: name.into(),
                title: title.into(),
                url: url.into(),
                destination,
                flathub,
                distribution: None,
            })
        })
        .collect())
}

pub fn search(runner: &Runner, remote: &Remote, query: &str, page: usize) -> Result<CatalogPage> {
    if let Some(distro) = remote.distribution {
        return Ok(distro.search(query, page, PAGE_SIZE));
    }
    if remote.flathub {
        let response = if query.is_empty() {
            flathub_collection(runner, "trending", page)
                .or_else(|_| flathub_search(runner, query, page))?
        } else {
            flathub_search(runner, query, page)?
        };
        let apps = response["hits"]
            .as_array()
            .ok_or_else(|| {
                PackliftError::Message("Flathub returned an invalid catalog response.".into())
            })?
            .iter()
            .filter_map(flathub_catalog_app)
            .collect();
        return Ok(CatalogPage {
            apps,
            has_next: response["totalPages"].as_u64().unwrap_or(0) > page as u64,
        });
    }
    // Flatpak's remote-ls doesn't have a search option. Avoid enumerating a
    // complete remote just to return a small first page; use its AppStream
    // catalog when present and only fall back to remote-ls otherwise.
    if let Ok(Some(root)) = appstream_root(runner, remote) {
        if let Ok(mut results) = appstream_search(runner, &root, query, page) {
            for app in &mut results.apps {
                if let Some(arch) = app.reference.split('/').nth(2) {
                    app.icon = Some(CatalogIcon::AppStream(root.join(arch).join("active/icons")));
                }
            }
            return Ok(results);
        }
    }
    let mut args = vec![
        "flatpak".into(),
        "remote-ls".into(),
        remote.destination.flag().into(),
        "--app".into(),
        "--columns=ref,name,description".into(),
    ];
    args.extend(["--".into(), remote.name.clone()]);
    let output = runner.capture(&args, false)?;
    let results = search_remote_list(&output, query, page)?;
    Ok(results)
}

fn appstream_search(
    runner: &Runner,
    root: &std::path::Path,
    query: &str,
    page: usize,
) -> Result<CatalogPage> {
    let query = query.to_lowercase();
    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    let mut loaded = false;
    for arch in ["x86_64", "aarch64", "i386", "arm"] {
        let path = root.join(arch).join("active/appstream.xml.gz");
        let bytes = match runner.capture_bytes_limited(
            &[
                "cat".into(),
                "--".into(),
                path.to_string_lossy().into_owned(),
            ],
            false,
            8 * 1024 * 1024,
        ) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let mut xml = String::new();
        flate2::read::GzDecoder::new(bytes.as_slice())
            .take(32 * 1024 * 1024 + 1)
            .read_to_string(&mut xml)?;
        if xml.len() > 32 * 1024 * 1024 {
            continue;
        }
        let Ok(document) = roxmltree::Document::parse(&xml) else {
            continue;
        };
        loaded = true;
        for component in document
            .descendants()
            .filter(|node| node.has_tag_name("component"))
        {
            if component
                .attribute("type")
                .is_some_and(|kind| !matches!(kind, "desktop" | "desktop-application"))
            {
                continue;
            }
            let Some(id) = component
                .children()
                .find(|node| node.has_tag_name("id"))
                .and_then(|node| node.text())
                .map(str::trim)
                .filter(|id| valid_app_id(id))
            else {
                continue;
            };
            let reference = component
                .descendants()
                .find(|node| {
                    node.has_tag_name("bundle") && node.attribute("type") == Some("flatpak")
                })
                .and_then(|bundle| bundle.text())
                .filter(|reference| {
                    reference.starts_with(&format!("app/{id}/"))
                        && reference
                            .split('/')
                            .all(|part| part.is_empty() || valid_path_component(part))
                })
                .map(str::to_owned)
                .unwrap_or_else(|| format!("app/{id}/{arch}/stable"));
            let name = component
                .children()
                .find(|node| node.has_tag_name("name"))
                .and_then(|node| node.text())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(id)
                .trim()
                .to_owned();
            let summary = component
                .children()
                .find(|node| node.has_tag_name("summary"))
                .and_then(|node| node.text())
                .unwrap_or_default()
                .trim()
                .to_owned();
            if !format!(
                "{name} {id} {summary} {}",
                reference.rsplit('/').next().unwrap_or_default()
            )
            .to_lowercase()
            .contains(&query)
                || !seen.insert(id.to_owned())
            {
                continue;
            }
            matches.push(CatalogApp {
                id: id.into(),
                name,
                summary,
                reference,
                icon: None,
            });
        }
    }
    if !loaded {
        return Err(PackliftError::Message("AppStream is unavailable.".into()));
    }
    matches.sort_by_cached_key(|app| (search_rank(app, &query), app.name.to_lowercase()));
    let start = page.saturating_sub(1) * PAGE_SIZE;
    let has_next = matches.len() > start + PAGE_SIZE;
    Ok(CatalogPage {
        apps: matches.into_iter().skip(start).take(PAGE_SIZE).collect(),
        has_next,
    })
}

fn collection_url(key: &str, page: usize, size: usize) -> String {
    let key = match key {
        "social-apps" => "category/Network/subcategories?subcategory=InstantMessaging",
        other => other,
    };
    let (path, filters) = key.split_once('?').unwrap_or((key, ""));
    format!("{FLATHUB_API}/collection/{path}?page={page}&per_page={size}&{filters}")
}

// Include the featured card and spare rows for apps already installed.
const TRENDING_BATCH: usize = PAGE_SIZE + 12;

pub fn cached_trending() -> Vec<CatalogApp> {
    [TRENDING_BATCH, PAGE_SIZE]
        .into_iter()
        .find_map(|size| {
            let bytes =
                stale_store_response(&collection_url("trending", 1, size), 8 * 1024 * 1024)?;
            let response: Value = serde_json::from_slice(&bytes).ok()?;
            let apps: Vec<_> = response["hits"]
                .as_array()?
                .iter()
                .filter_map(flathub_catalog_app)
                .take(PAGE_SIZE)
                .collect();
            (!apps.is_empty()).then_some(apps)
        })
        .unwrap_or_default()
}

fn flathub_collection(runner: &Runner, key: &str, page: usize) -> Result<Value> {
    let size = if key == "trending" {
        TRENDING_BATCH
    } else {
        PAGE_SIZE
    };
    let url = collection_url(key, page, size);
    Ok(serde_json::from_slice(&fetch_with_timeout(
        runner,
        &url,
        None,
        10,
        8 * 1024 * 1024,
    )?)?)
}

pub fn discovery_page(runner: &Runner, collection: &str, page: usize) -> Result<CatalogPage> {
    let response = if let Some(query) = discovery_search_query(collection) {
        flathub_search(runner, query, page)?
    } else {
        flathub_collection(runner, collection, page)?
    };
    let apps = response["hits"]
        .as_array()
        .ok_or_else(|| {
            PackliftError::Message("Flathub returned an invalid catalog response.".into())
        })?
        .iter()
        .filter_map(flathub_catalog_app)
        .collect();
    Ok(CatalogPage {
        apps,
        has_next: response["totalPages"].as_u64().unwrap_or(0) > page as u64,
    })
}

fn discovery_search_query(collection: &str) -> Option<&'static str> {
    match collection {
        "game-launchers" => Some("game launcher"),
        _ => None,
    }
}

fn flathub_search(runner: &Runner, query: &str, page: usize) -> Result<Value> {
    let body = json!({"query": query, "page": page, "hits_per_page": PAGE_SIZE}).to_string();
    Ok(serde_json::from_slice(&fetch(
        runner,
        &format!("{FLATHUB_API}/search"),
        Some(&body),
    )?)?)
}

pub fn desktop_search(runner: &Runner, query: &str) -> Result<Vec<CatalogApp>> {
    let body = json!({"query": query, "page": 1, "hits_per_page": 8}).to_string();
    let response: Value = serde_json::from_slice(&fetch_with_timeout(
        runner,
        &format!("{FLATHUB_API}/search"),
        Some(&body),
        5,
        512 * 1024,
    )?)?;
    Ok(response["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(flathub_catalog_app)
        .take(8)
        .collect())
}

fn flathub_catalog_app(hit: &Value) -> Option<CatalogApp> {
    let id = hit["app_id"].as_str().filter(|id| valid_app_id(id))?;
    let name = hit["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(id);
    Some(CatalogApp {
        id: id.into(),
        name: name.into(),
        summary: hit["summary"].as_str().unwrap_or_default().into(),
        reference: id.into(),
        icon: Some(CatalogIcon::Flathub(
            hit["icon"]
                .as_str()
                .filter(|url| flathub_media(url))
                .map(str::to_owned),
        )),
    })
}

pub fn suggested_apps(
    runner: &Runner,
    remote: &Remote,
    id: &str,
    category: Option<&str>,
) -> Vec<(Remote, CatalogApp)> {
    let mut apps: Vec<_> = category
        .filter(|_| remote.flathub)
        .and_then(|category| similar_apps(runner, id, category).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|app| (remote.clone(), app))
        .collect();
    if apps.len() < SUGGESTION_LIMIT {
        if let Ok(remotes) = catalog_remotes(runner, Destination::User) {
            let mut seen: HashSet<_> = apps.iter().map(|(_, app)| app.id.clone()).collect();
            if let Ok(page) = CatalogSearch::new(remotes, String::new()).page(runner, 1) {
                let remaining = SUGGESTION_LIMIT - apps.len();
                apps.extend(
                    page.apps
                        .into_iter()
                        .filter(|(_, app)| app.id != id && seen.insert(app.id.clone()))
                        .take(remaining),
                );
            }
        }
    }
    apps
}

pub fn similar_apps(runner: &Runner, id: &str, category: &str) -> Result<Vec<CatalogApp>> {
    let response = flathub_search(runner, category, 1)?;
    let mut seen = HashSet::new();
    Ok(response["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|hit| {
            hit["main_categories"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(category))
                || hit["sub_categories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|name| name.as_str() == Some(category))
        })
        .filter_map(flathub_catalog_app)
        .filter(|app| app.id != id && seen.insert(app.id.clone()))
        .take(SUGGESTION_LIMIT)
        .collect())
}

#[derive(Clone, Default)]
pub struct FlathubFacts {
    pub download_size: Option<u64>,
    pub installs_last_month: Option<u64>,
    pub permissions: Option<Vec<(&'static str, String)>>,
}

pub fn flathub_facts(runner: &Runner, app: &CatalogApp) -> FlathubFacts {
    if !valid_app_id(&app.id) {
        return FlathubFacts::default();
    }
    let branch = app.reference.rsplit_once('/').map(|(_, branch)| branch);
    let summary_url = format!("{FLATHUB_API}/summary/{}", app.id);
    let summary_url = match branch.filter(|branch| valid_path_component(branch)) {
        Some(branch) => format!("{summary_url}?branch={branch}"),
        None => summary_url,
    };
    let request = |url: &str| -> Option<Value> {
        let bytes = fetch_with_timeout(runner, url, None, 8, 2 * 1024 * 1024).ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    let (summary, stats) = thread::scope(|tasks| {
        let monthly = format!("{FLATHUB_API}/stats/{}", app.id);
        let stats = tasks.spawn(move || request(&monthly));
        (request(&summary_url), stats.join().ok().flatten())
    });
    let permissions = summary.as_ref().and_then(|summary| {
        let permissions = summary["metadata"]["permissions"].as_object()?;
        Some(
            [
                ("Shared resources", "shared"),
                ("Files", "filesystems"),
                ("Devices", "devices"),
                ("Sockets", "sockets"),
                ("Session bus", "session-bus"),
                ("System bus", "system-bus"),
            ]
            .into_iter()
            .filter_map(|(label, key)| {
                let permission = permissions.get(key)?;
                let values = if let Some(values) = permission.as_array() {
                    values
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                } else if let Some(values) = permission.as_object() {
                    values
                        .keys()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    String::new()
                };
                (!values.is_empty()).then_some((label, values))
            })
            .collect(),
        )
    });
    FlathubFacts {
        download_size: summary
            .as_ref()
            .and_then(|summary| summary["download_size"].as_u64()),
        installs_last_month: stats
            .as_ref()
            .and_then(|stats| stats["installs_last_month"].as_u64()),
        permissions,
    }
}

pub struct ReviewSummary {
    pub ratings: [u64; 5],
    pub reviews: Vec<AppReview>,
}

pub struct AppReview {
    pub stars: usize,
    pub title: String,
    pub body: String,
    pub author: String,
    pub timestamp: Option<i64>,
}

pub fn reviews(runner: &Runner, id: &str, locale: &str, version: &str) -> Option<ReviewSummary> {
    if !valid_app_id(id) {
        return None;
    }
    const ODRS: &str = "https://odrs.gnome.org/1.0/reviews/api";
    let request = |url: &str, post: Option<&str>| -> Option<Value> {
        let bytes = fetch_with_timeout(runner, url, post, 6, 512 * 1024).ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    // Read-only reviews do not need a user identifier.
    let body =
        json!({"app_id": id, "locale": locale, "distro": "Linux", "version": version, "limit": 12})
            .to_string();
    let (ratings, reviews) = thread::scope(|tasks| {
        let ratings = tasks.spawn(|| request(&format!("{ODRS}/ratings/{id}"), None));
        let reviews = request(&format!("{ODRS}/fetch"), Some(&body));
        (ratings.join().ok().flatten(), reviews)
    });
    let reviews = reviews.as_ref().and_then(Value::as_array);
    if reviews.is_none() && ratings.is_none() {
        return None;
    }
    let ratings = std::array::from_fn(|index| {
        ratings
            .as_ref()
            .and_then(|entry| entry[format!("star{}", index + 1)].as_u64())
            .unwrap_or(0)
    });
    let reviews = reviews
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let percent = entry["rating"]
                .as_u64()
                .filter(|value| (20..=100).contains(value))?;
            let text = |key: &str, limit: usize| -> String {
                entry[key]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(limit)
                    .collect()
            };
            let title = text("summary", 160);
            let body = text("description", 1600);
            if title.is_empty() && body.is_empty() {
                return None;
            }
            Some(AppReview {
                stars: (percent as usize / 20).clamp(1, 5),
                title,
                body,
                author: text("user_display", 80),
                timestamp: entry["date_created"].as_f64().map(|value| value as i64),
            })
        })
        .collect();
    Some(ReviewSummary { ratings, reviews })
}

const APP_LINKS: [(&str, &str); 9] = [
    ("homepage", "Project website"),
    ("vcs_browser", "Source code"),
    ("bugtracker", "Issue tracker"),
    ("contribute", "Contribute"),
    ("help", "Help"),
    ("faq", "FAQ"),
    ("translate", "Translate"),
    ("donation", "Donate"),
    ("contact", "Contact"),
];

fn search_rank(app: &CatalogApp, query: &str) -> u8 {
    let name = app.name.to_lowercase();
    let id = app.id.to_lowercase();
    if name == query || id == query {
        0
    } else if name.starts_with(query) {
        1
    } else if name.contains(query) || id.contains(query) {
        2
    } else {
        3
    }
}

fn search_remote_list(output: &str, query: &str, page: usize) -> Result<CatalogPage> {
    let query = query.to_lowercase();
    let mut apps: Vec<_> = output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let reference = fields.next()?.trim_start_matches("app/");
            let mut parts = reference.split('/');
            let id = parts.next().filter(|id| valid_app_id(id))?;
            let arch = parts.next()?;
            let branch = parts.next()?;
            if !valid_path_component(arch)
                || !valid_path_component(branch)
                || parts.next().is_some()
            {
                return None;
            }
            let name = fields.next().filter(|name| !name.is_empty()).unwrap_or(id);
            let summary = fields.next().unwrap_or_default();
            format!("{name} {id} {summary} {branch}")
                .to_lowercase()
                .contains(&query)
                .then(|| CatalogApp {
                    id: id.into(),
                    name: name.into(),
                    summary: summary.into(),
                    reference: format!("app/{reference}"),
                    icon: None,
                })
        })
        .collect();
    apps.sort_by_cached_key(|app| (search_rank(app, &query), app.name.to_lowercase()));
    let offset = page.saturating_sub(1) * PAGE_SIZE;
    let has_next = apps.len() > offset + PAGE_SIZE;
    Ok(CatalogPage {
        apps: apps.into_iter().skip(offset).take(PAGE_SIZE).collect(),
        has_next,
    })
}

pub fn app_details(runner: &Runner, remote: &Remote, app: &CatalogApp) -> Result<AppDetails> {
    if remote.distribution.is_some() {
        return Ok(AppDetails {
            description: app.summary.clone(),
            ..Default::default()
        });
    }
    if !valid_app_id(&app.id) {
        return Ok(AppDetails::default());
    }
    if !remote.flathub {
        return local_app_details(runner, remote, app);
    }
    let metadata: Value = serde_json::from_slice(&fetch_with_timeout(
        runner,
        &format!("{FLATHUB_API}/appstream/{}", app.id),
        None,
        8,
        4 * 1024 * 1024,
    )?)?;
    let screenshots = metadata["screenshots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|shot| {
            let sizes = shot["sizes"].as_array()?;
            let sizes = sizes.iter().filter_map(|size| {
                let url = size["src"].as_str().filter(|url| flathub_media(url))?;
                let dimension = |key: &str| {
                    size[key]
                        .as_u64()
                        .or_else(|| size[key].as_str()?.parse().ok())
                        .unwrap_or(0)
                };
                Some((dimension("width"), dimension("height"), url.to_owned()))
            });
            Screenshot::from_sizes(sizes, shot["caption"].as_str().unwrap_or("").into())
        })
        .take(8)
        .collect();
    let releases = metadata["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|release| release["type"].as_str() != Some("development"))
        .filter_map(|release| {
            let version = release["version"].as_str()?.trim();
            (!version.is_empty()).then(|| Release {
                version: version.into(),
                notes: appstream_fragment(release["description"].as_str().unwrap_or_default()),
                date: None,
                timestamp: release["timestamp"]
                    .as_i64()
                    .or_else(|| release["timestamp"].as_str()?.parse().ok()),
            })
        })
        .take(20)
        .collect();
    let mut links = vec![(
        "Flathub page",
        format!("https://flathub.org/apps/{}", app.id),
    )];
    links.extend(APP_LINKS.into_iter().filter_map(|(key, label)| {
        metadata["urls"][key]
            .as_str()
            .filter(|url| https_url(url))
            .map(|url| (label, url.to_owned()))
    }));
    if let Some(url) = metadata["metadata"]["flathub::manifest"]
        .as_str()
        .filter(|url| https_url(url))
    {
        links.push(("Manifest", url.to_owned()));
    } else if metadata["metadata"]["flathub::manifest"].is_null() {
        links.push((
            "Build repository",
            format!("https://github.com/flathub/{}", app.id),
        ));
    }
    Ok(AppDetails {
        developer: metadata["developer_name"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .into(),
        license: metadata["project_license"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .into(),
        description: appstream_fragment(metadata["description"].as_str().unwrap_or_default()),
        releases,
        screenshots,
        links,
        category: metadata["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|value| {
                value
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
            }),
        free_software: metadata["is_free_license"].as_bool(),
        adaptive: metadata["isMobileFriendly"].as_bool(),
        age: metadata["content_rating_details"]["en_US"]["minimumAge"].as_u64(),
    })
}

fn appstream_fragment(markup: &str) -> String {
    let wrapped = format!("<description>{markup}</description>");
    roxmltree::Document::parse(&wrapped)
        .map(|document| appstream_text(document.root_element()))
        .unwrap_or_default()
}

fn appstream_text(description: roxmltree::Node<'_, '_>) -> String {
    let mut blocks = Vec::new();
    let normalize = |node: roxmltree::Node<'_, '_>| {
        node.descendants()
            .filter(roxmltree::Node::is_text)
            .filter_map(|text| text.text())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    for section in description.children().filter(roxmltree::Node::is_element) {
        if section
            .attribute(("http://www.w3.org/XML/1998/namespace", "lang"))
            .is_some()
        {
            continue;
        }
        match section.tag_name().name() {
            "p" => blocks.push(normalize(section)),
            "ul" | "ol" => {
                let items = section
                    .children()
                    .filter(|item| item.has_tag_name("li"))
                    .map(normalize)
                    .filter(|item| !item.is_empty())
                    .enumerate()
                    .map(|(index, item)| {
                        if section.has_tag_name("ol") {
                            format!("{}. {item}", index + 1)
                        } else {
                            format!("• {item}")
                        }
                    })
                    .collect::<Vec<_>>();
                blocks.push(items.join("\n"));
            }
            _ => {}
        }
    }
    if blocks.is_empty() && !description.children().any(|node| node.is_element()) {
        return normalize(description);
    }
    blocks
        .into_iter()
        .filter(|block| !block.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn screenshot_bytes(runner: &Runner, url: &str) -> Result<Vec<u8>> {
    if !https_url(url) {
        return Err(PackliftError::Message("Invalid screenshot address.".into()));
    }
    fetch_with_timeout(runner, url, None, 18, 8 * 1024 * 1024)
}

const ICON_LIMIT: u64 = 1024 * 1024;

fn usable_icon(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.len() >= 24
        || bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")
        || String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).contains("<svg")
}

fn appstream_icon(runner: &Runner, directories: &[PathBuf], id: &str) -> Option<Vec<u8>> {
    let mut paths = Vec::new();
    for size in ["128x128@2", "128x128", "64x64@2", "64x64"] {
        for directory in directories {
            let path = directory.join(size).join(format!("{id}.png"));
            if let Ok(file) = fs::File::open(&path) {
                let mut bytes = Vec::new();
                if file.take(ICON_LIMIT + 1).read_to_end(&mut bytes).is_ok()
                    && bytes.len() as u64 <= ICON_LIMIT
                    && usable_icon(&bytes)
                {
                    return Some(bytes);
                }
            }
            paths.push(path.to_string_lossy().into_owned());
        }
    }
    if !runner.sandbox {
        return None;
    }
    // System AppStream data may only be visible on the host. Use one call
    // for all sizes, with paths passed as positional arguments.
    let mut args = vec!["sh".into(), "-c".into(),
        r#"for path do if test -f "$path" && test -s "$path"; then exec cat -- "$path"; fi; done; exit 1"#.into(),
        "packlift".into()];
    args.extend(paths);
    runner
        .capture_bytes_limited(&args, false, ICON_LIMIT)
        .ok()
        .filter(|bytes| usable_icon(bytes))
}

fn flathub_icon_directories() -> [PathBuf; 2] {
    let user = std::env::var_os("FLATPAK_USER_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::system::data_home().join("flatpak"));
    let system = std::env::var_os("FLATPAK_SYSTEM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/flatpak"));
    [user, system].map(|root| {
        root.join("appstream/flathub")
            .join(std::env::consts::ARCH)
            .join("active/icons")
    })
}

fn fetch_catalog_icon(runner: &Runner, url: &str) -> Option<Vec<u8>> {
    if !flathub_media(url) {
        return None;
    }
    // A media URL includes the content hash. Reuse it across sessions and
    // never replace working artwork with an empty response or an error page.
    if let Some(bytes) = stale_store_response(url, ICON_LIMIT).filter(|bytes| usable_icon(bytes)) {
        return Some(bytes);
    }
    let bytes = fetch_once(runner, url, None, 8, ICON_LIMIT, None).ok()?;
    if !usable_icon(&bytes) {
        return None;
    }
    cache_store_response(url, &bytes);
    Some(bytes)
}

pub fn catalog_icon_bytes(runner: &Runner, icon: &CatalogIcon, id: &str) -> Option<Vec<u8>> {
    if !valid_app_id(id) {
        return None;
    }
    match icon {
        CatalogIcon::Flathub(url) => {
            if let Some(bytes) = url
                .as_deref()
                .filter(|url| flathub_media(url))
                .and_then(|url| stale_store_response(url, ICON_LIMIT))
                .filter(|bytes| usable_icon(bytes))
                .or_else(|| appstream_icon(runner, &flathub_icon_directories(), id))
            {
                return Some(bytes);
            }
            if let Some(url) = url {
                if let Some(icon) = fetch_catalog_icon(runner, url) {
                    return Some(icon);
                }
                let small = url
                    .replace("/icons/128x128@2/", "/icons/64x64/")
                    .replace("/icons/128x128/", "/icons/64x64/");
                if small != *url {
                    if let Some(bytes) = fetch_catalog_icon(runner, &small) {
                        return Some(bytes);
                    }
                }
            }
            let metadata = fetch_with_timeout(
                runner,
                &format!("{FLATHUB_API}/appstream/{id}"),
                None,
                8,
                2 * 1024 * 1024,
            )
            .ok()?;
            let metadata: Value = serde_json::from_slice(&metadata).ok()?;
            let icon = metadata["icon"].as_str()?;
            fetch_catalog_icon(runner, icon)
        }
        CatalogIcon::AppStream(directory) => {
            appstream_icon(runner, std::slice::from_ref(directory), id)
        }
    }
}

fn appstream_root(runner: &Runner, remote: &Remote) -> Result<Option<PathBuf>> {
    if !valid_path_component(&remote.name) {
        return Ok(None);
    }
    let installation = match remote.destination {
        Destination::User => std::env::var_os("FLATPAK_USER_DIR")
            .map(PathBuf::from)
            .or_else(|| Some(crate::system::data_home().join("flatpak"))),
        Destination::System => system_installation_path(runner)?,
    };
    Ok(installation.map(|path| path.join("appstream").join(&remote.name)))
}

fn local_app_details(runner: &Runner, remote: &Remote, app: &CatalogApp) -> Result<AppDetails> {
    let arch = app.reference.split('/').nth(2).unwrap_or_default();
    if !valid_path_component(arch) {
        return Ok(AppDetails::default());
    }
    let Some(root) = appstream_root(runner, remote)? else {
        return Ok(AppDetails::default());
    };
    let path = root.join(arch).join("active/appstream.xml.gz");
    const COMPRESSED_LIMIT: u64 = 8 * 1024 * 1024;
    const XML_LIMIT: u64 = 32 * 1024 * 1024;
    let Ok(bytes) = runner.capture_bytes_limited(
        &[
            "cat".into(),
            "--".into(),
            path.to_string_lossy().into_owned(),
        ],
        false,
        COMPRESSED_LIMIT,
    ) else {
        return Ok(AppDetails::default());
    };
    let mut xml = String::new();
    flate2::read::GzDecoder::new(bytes.as_slice())
        .take(XML_LIMIT + 1)
        .read_to_string(&mut xml)?;
    if xml.len() as u64 > XML_LIMIT {
        return Err(PackliftError::Message(
            "The AppStream catalog is too large.".into(),
        ));
    }
    details_from_appstream(&xml, app)
}

fn system_installation_path(runner: &Runner) -> Result<Option<PathBuf>> {
    let paths = runner.capture(&["flatpak".into(), "--installations".into()], false)?;
    let mut paths = paths.lines().filter(|path| path.starts_with('/'));
    Ok(paths.next().map(|first| {
        PathBuf::from(if first == "/var/lib/flatpak" {
            first
        } else {
            paths
                .find(|path| *path == "/var/lib/flatpak")
                .unwrap_or(first)
        })
    }))
}

fn details_from_appstream(xml: &str, app: &CatalogApp) -> Result<AppDetails> {
    let document = roxmltree::Document::parse(xml)
        .map_err(|error| PackliftError::Message(format!("Invalid AppStream metadata: {error}")))?;
    let base = document
        .root_element()
        .attribute("media_baseurl")
        .filter(|base| https_url(base));
    let component = document
        .descendants()
        .filter(|node| node.has_tag_name("component"))
        .find(|component| {
            let mut fields = component
                .children()
                .filter(|node| {
                    node.has_tag_name("bundle") && node.attribute("type") == Some("flatpak")
                })
                .peekable();
            if fields.peek().is_some() {
                fields.any(|node| node.text().map(str::trim) == Some(app.reference.as_str()))
            } else {
                component.children().any(|node| {
                    node.has_tag_name("id")
                        && node
                            .text()
                            .is_some_and(|id| id.trim().trim_end_matches(".desktop") == app.id)
                })
            }
        });
    let Some(component) = component else {
        return Ok(AppDetails::default());
    };
    let field = |name| component.children().find(|node| node.has_tag_name(name));
    let screenshots = component
        .descendants()
        .filter(|node| node.has_tag_name("screenshot"))
        .filter_map(|shot| {
            let sizes = shot
                .children()
                .filter(|node| node.has_tag_name("image"))
                .filter_map(|image| {
                    let text = image.text()?.trim();
                    let url = if https_url(text) {
                        text.to_owned()
                    } else if !text.is_empty()
                        && !text.contains(':')
                        && !text.starts_with("//")
                        && !text.contains(char::is_control)
                    {
                        format!(
                            "{}/{}",
                            base?.trim_end_matches('/'),
                            text.trim_start_matches('/')
                        )
                    } else {
                        return None;
                    };
                    let dimension = |key| {
                        image
                            .attribute(key)
                            .and_then(|value| value.parse::<u64>().ok())
                            .unwrap_or(0)
                    };
                    Some((dimension("width"), dimension("height"), url))
                });
            let caption = shot
                .children()
                .find(|node| node.has_tag_name("caption"))
                .and_then(|node| node.text())
                .unwrap_or_default()
                .into();
            Screenshot::from_sizes(sizes, caption)
        })
        .take(8)
        .collect();
    let developer = field("developer")
        .and_then(|node| {
            node.children()
                .find(|child| child.has_tag_name("name"))
                .and_then(|child| child.text())
        })
        .or_else(|| field("developer_name").and_then(|node| node.text()));
    let releases = field("releases")
        .into_iter()
        .flat_map(|node| node.children())
        .filter(|node| {
            node.has_tag_name("release") && node.attribute("type") != Some("development")
        })
        .filter_map(|node| {
            let version = node.attribute("version")?.trim();
            (!version.is_empty()).then(|| Release {
                version: version.into(),
                date: node.attribute("date").map(str::to_owned),
                timestamp: node
                    .attribute("timestamp")
                    .and_then(|value| value.parse().ok()),
                notes: node
                    .children()
                    .find(|child| child.has_tag_name("description"))
                    .map(appstream_text)
                    .unwrap_or_default(),
            })
        })
        .take(20)
        .collect();
    let links = component
        .children()
        .filter(|node| node.has_tag_name("url"))
        .filter_map(|node| {
            let key = node.attribute("type")?;
            let (_, label) = APP_LINKS.iter().find(|(candidate, _)| *candidate == key)?;
            let url = node.text()?.trim();
            https_url(url).then(|| (*label, url.to_owned()))
        })
        .collect();
    Ok(AppDetails {
        developer: developer.unwrap_or_default().trim().into(),
        license: field("project_license")
            .and_then(|node| node.text())
            .unwrap_or_default()
            .trim()
            .into(),
        description: field("description").map(appstream_text).unwrap_or_default(),
        releases,
        screenshots,
        links,
        ..AppDetails::default()
    })
}

pub fn install(runner: &Runner, remote: &Remote, app: &CatalogApp) -> Result<()> {
    if remote.distribution.is_some() {
        return Err(PackliftError::Message(
            "Expected a Flatpak repository.".into(),
        ));
    }
    if !host_access_available() {
        return Err(PackliftError::HostAccessRequired);
    }
    if !valid_app_id(&app.id) {
        return Err(PackliftError::Message(
            "Invalid Flatpak application ID.".into(),
        ));
    }
    let _operation = operation(&runner.data)?;
    runner.write("Preparing Flatpak installation");
    let flag = remote.destination.flag();
    let name = if remote.name.is_empty() && remote.flathub {
        let available = configured_remotes(runner, remote.destination, false)?;
        if let Some(flathub) = available.into_iter().find(|remote| remote.flathub) {
            flathub.name
        } else {
            let configured = configured_remotes(runner, remote.destination, true)?;
            let name = (1..)
                .map(|counter| {
                    if counter == 1 {
                        "flathub".into()
                    } else {
                        format!("flathub-{counter}")
                    }
                })
                .find(|name| !configured.iter().any(|remote| remote.name == *name))
                .unwrap();
            runner.run(
                &[
                    "flatpak".into(),
                    "remote-add".into(),
                    flag.into(),
                    "--".into(),
                    name.clone(),
                    FLATHUB_REPO.into(),
                ],
                false,
                true,
                true,
            )?;
            name
        }
    } else {
        if !configured_remotes(runner, remote.destination, false)?
            .iter()
            .any(|configured| configured.name == remote.name && configured.url == remote.url)
        {
            return Err(PackliftError::Message(
                "The selected Flatpak repository changed. Open the store again.".into(),
            ));
        }
        remote.name.clone()
    };
    runner.run_flatpak_transaction(&[
        "flatpak".into(),
        "install".into(),
        flag.into(),
        "--app".into(),
        "--assumeyes".into(),
        "--".into(),
        name,
        app.reference.clone(),
    ])?;
    Ok(())
}

fn fetch(runner: &Runner, url: &str, post: Option<&str>) -> Result<Vec<u8>> {
    fetch_with_timeout(runner, url, post, 18, 2 * 1024 * 1024)
}

fn fetch_with_timeout(
    runner: &Runner,
    url: &str,
    post: Option<&str>,
    seconds: u32,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    if post.is_none() {
        if let Some(cached) = cached_store_response(url, max_bytes) {
            return Ok(cached);
        }
    }
    let cached = post
        .is_none()
        .then(|| stale_store_response(url, max_bytes))
        .flatten();
    #[cfg(feature = "gui")]
    if !gio::NetworkMonitor::default().is_network_available() {
        if let Some(cached) = cached {
            return Ok(cached);
        }
        return Err(PackliftError::Message(
            "No network connection is available. Reconnect and try again.".into(),
        ));
    }
    // A validator without a cached body would turn a successful 304 into
    // an empty catalog. Only revalidate entries we can actually reuse.
    let etag_path = post.is_none().then(|| store_etag_path(url));
    // curl can abort before sending a request if --etag-save cannot open
    // its output. Prepare the directory even on the first catalog request.
    let mut etag_path = etag_path.filter(|path| {
        (cached.is_some() || !path.exists()) && prepare_cache_directory(path).is_some()
    });
    let mut last_error = None;
    for attempt in 0..3_u32 {
        // A host curl may have different filesystem access than the sandbox.
        // Retry without validators if the first transfer failed.
        let validator = etag_path.take();
        match fetch_once(runner, url, post, seconds, max_bytes, validator.as_deref()) {
            Ok(bytes) if bytes.is_empty() && cached.is_none() => {
                last_error = Some(PackliftError::Message("Empty store response.".into()));
            }
            Ok(bytes) => {
                if post.is_none() {
                    if bytes.is_empty() {
                        if let Some(cached) = cached.as_deref() {
                            cache_store_response(url, cached);
                            return Ok(cached.to_vec());
                        }
                    }
                    cache_store_response(url, &bytes);
                }
                return Ok(bytes);
            }
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    // Short exponential delay with bounded jitter avoids retry
                    // bursts while keeping store failures responsive.
                    let jitter = (std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |duration| duration.subsec_millis())
                        % 350) as u64;
                    std::thread::sleep(std::time::Duration::from_millis(
                        350 * (1 << attempt) + jitter,
                    ));
                }
            }
        }
    }
    if let Some(cached) = cached {
        return Ok(cached);
    }
    Err(last_error.unwrap_or_else(|| PackliftError::Message("The request failed.".into())))
}

fn store_cache_path(url: &str) -> PathBuf {
    let digest = Sha256::digest(url.as_bytes());
    let key = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    crate::system::packlift_data_dir()
        .join("store-cache")
        .join(key)
}

fn cached_store_response(url: &str, max_bytes: u64) -> Option<Vec<u8>> {
    store_response(url, max_bytes, Some(Duration::from_secs(30 * 60)))
}

fn stale_store_response(url: &str, max_bytes: u64) -> Option<Vec<u8>> {
    store_response(url, max_bytes, None)
}

fn store_response(url: &str, max_bytes: u64, max_age: Option<Duration>) -> Option<Vec<u8>> {
    let path = store_cache_path(url);
    let metadata = fs::symlink_metadata(&path).ok()?;
    let expired = match max_age {
        Some(max_age) => {
            SystemTime::now()
                .duration_since(metadata.modified().ok()?)
                .ok()?
                > max_age
        }
        None => false,
    };
    if !metadata.file_type().is_file()
        || metadata.len() == 0
        || metadata.len() > max_bytes
        || expired
    {
        return None;
    }
    fs::read(path).ok()
}

fn store_etag_path(url: &str) -> PathBuf {
    store_cache_path(url).with_extension("etag")
}

fn prepare_cache_directory(path: &Path) -> Option<&Path> {
    let parent = path.parent()?;
    fs::create_dir_all(parent).ok()?;
    if !fs::symlink_metadata(parent).ok()?.file_type().is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }
    Some(parent)
}

fn cache_store_response(url: &str, bytes: &[u8]) {
    let path = store_cache_path(url);
    let Some(parent) = prepare_cache_directory(&path) else {
        return;
    };
    let temp = path.with_extension(format!(
        "tmp-{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos())
    ));
    if fs::write(&temp, bytes).is_ok() {
        let _ = fs::rename(temp, &path);
        static WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        // Avoid a full directory scan for every icon in a grid.
        let writes = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if writes.is_multiple_of(16) || bytes.len() >= 4 * 1024 * 1024 {
            prune_store_cache(parent);
        }
    }
}

fn prune_store_cache(directory: &Path) {
    const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
    const MAX_ENTRIES: usize = 512;
    const MAX_BYTES: u64 = 256 * 1024 * 1024;

    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return;
    };
    if !metadata.file_type().is_dir() {
        return;
    }
    let now = SystemTime::now();
    let mut entries = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            if !metadata.file_type().is_file() {
                return None;
            }
            let modified = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if now.duration_since(modified).unwrap_or_default() > MAX_AGE {
                let _ = fs::remove_file(entry.path());
                return None;
            }
            Some((modified, metadata.len(), entry.path()))
        })
        .collect::<Vec<_>>();
    entries.sort_by_key(|(modified, _, _)| *modified);
    let mut total_bytes = entries.iter().map(|(_, size, _)| *size).sum::<u64>();
    while entries.len() > MAX_ENTRIES || total_bytes > MAX_BYTES {
        let (_, size, path) = entries.remove(0);
        let _ = fs::remove_file(path);
        total_bytes = total_bytes.saturating_sub(size);
    }
}

fn fetch_once(
    runner: &Runner,
    url: &str,
    post: Option<&str>,
    seconds: u32,
    max_bytes: u64,
    etag_path: Option<&Path>,
) -> Result<Vec<u8>> {
    let local = runner.sandbox && Path::new("/usr/bin/curl").is_file();
    if !local && !runner.available("curl") {
        if !runner.available("wget") {
            return Err(PackliftError::Message(
                "The store requires curl or wget on the host.".into(),
            ));
        }
        let mut args = vec![
            "wget".into(),
            "--no-config".into(),
            "--https-only".into(),
            "--max-redirect=5".into(),
            "--timeout=8".into(),
            "--tries=1".into(),
            "--quiet".into(),
            "-O".into(),
            "-".into(),
        ];
        if let Some(post) = post {
            args.extend([
                "--header=Content-Type: application/json".into(),
                format!("--post-data={post}"),
            ]);
        }
        args.extend(["--".into(), url.into()]);
        return runner.capture_bytes_limited(&args, false, max_bytes);
    }
    let mut args = vec![
        "curl".into(),
        "--disable".into(),
        "--fail".into(),
        "--location".into(),
        "--max-redirs".into(),
        "5".into(),
        "--silent".into(),
        "--show-error".into(),
        "--proto".into(),
        "=https".into(),
        "--connect-timeout".into(),
        "6".into(),
        "--max-time".into(),
        seconds.to_string(),
        "--max-filesize".into(),
        max_bytes.to_string(),
    ];
    if let Some(path) = etag_path {
        let metadata = fs::symlink_metadata(path);
        let safe_to_save = metadata
            .as_ref()
            .is_ok_and(|metadata| metadata.file_type().is_file())
            || metadata
                .as_ref()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if safe_to_save {
            if metadata
                .as_ref()
                .is_ok_and(|metadata| metadata.file_type().is_file())
            {
                args.extend(["--etag-compare".into(), path.to_string_lossy().into_owned()]);
            }
            args.extend(["--etag-save".into(), path.to_string_lossy().into_owned()]);
        }
    }
    if let Some(post) = post {
        args.extend([
            "--header".into(),
            "Content-Type: application/json".into(),
            "--data-binary".into(),
            post.into(),
        ]);
    }
    args.extend(["--".into(), url.into()]);
    runner.capture_bytes_limited(&args, local, max_bytes)
}

fn valid_app_id(id: &str) -> bool {
    id.split('.').count() >= 3
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
        })
}

fn flathub_media(url: &str) -> bool {
    url.starts_with("https://dl.flathub.org/media/") && https_url(url)
}

fn https_url(url: &str) -> bool {
    url.starts_with("https://") && !url.contains(char::is_control)
}

fn valid_path_component(component: &str) -> bool {
    !component.is_empty()
        && !matches!(component, "." | "..")
        && component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_catalog_icons_prefer_valid_high_resolution_from_either_scope() {
        let root =
            std::env::temp_dir().join(format!("packlift-store-icons-{}", std::process::id()));
        let dirs = [root.join("user"), root.join("system")];
        let runner = Runner::new(Some(root.clone()), std::sync::Arc::new(|_| {})).unwrap();
        let png = include_bytes!("../data/io.github.luis_gustavo_git_hub.Packlift.png");
        let id = "org.mozilla.firefox";
        for dir in &dirs {
            fs::create_dir_all(dir.join("128x128")).unwrap();
        }
        fs::write(
            dirs[0].join("128x128/org.mozilla.firefox.png"),
            b"<html>error</html>",
        )
        .unwrap();
        fs::write(dirs[1].join("128x128/org.mozilla.firefox.png"), png).unwrap();
        assert_eq!(appstream_icon(&runner, &dirs, id).unwrap(), png.as_slice());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn catalog_keeps_the_published_icon_url() {
        let url = "https://dl.flathub.org/media/org/example/App/icons/128x128/org.example.App.png";
        let hit = serde_json::json!({"app_id":"org.example.App","icon":url});
        assert_eq!(
            flathub_catalog_app(&hit).unwrap().icon,
            Some(CatalogIcon::Flathub(Some(url.into())))
        );
    }

    #[test]
    fn first_store_request_can_write_its_validator_before_the_body_exists() {
        let root =
            std::env::temp_dir().join(format!("packlift-first-fetch-{}", std::process::id()));
        let validator = root.join("store-cache/app.etag");
        assert_eq!(prepare_cache_directory(&validator), validator.parent());
        fs::write(&validator, b"etag").unwrap();
        assert!(prepare_cache_directory(&validator.join("nested")).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn store_cache_pruning_removes_stale_and_excess_entries_without_following_links() {
        let root = std::env::temp_dir().join(format!(
            "packlift-store-cache-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let cache = root.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let stale = cache.join("stale");
        let file = fs::File::create(&stale).unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(SystemTime::now() - Duration::from_secs(40 * 24 * 60 * 60)),
        )
        .unwrap();
        for index in 0..520 {
            fs::write(cache.join(format!("entry-{index}")), b"cached").unwrap();
        }
        let target = root.join("outside");
        fs::write(&target, b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, cache.join("linked-entry")).unwrap();

        prune_store_cache(&cache);

        assert!(!stale.exists());
        assert!(fs::read_dir(&cache).unwrap().count() <= 513);
        assert_eq!(fs::read(target).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn configured_remote_results_keep_the_exact_branch_and_architecture() {
        let text = "org.example.App/x86_64/stable\tExample App\tA test editor\norg.example.Other/x86_64/beta\tOther\tOther app\n";
        let page = search_remote_list(text, "editor", 1).unwrap();
        assert_eq!(page.apps.len(), 1);
        assert_eq!(page.apps[0].reference, "app/org.example.App/x86_64/stable");
        assert!(!page.has_next);
    }

    #[test]
    fn category_tiles_use_the_requested_page_and_keep_their_filters() {
        for collection in [
            "category/Graphics",
            "category/Office",
            "category/Game",
            "social-apps",
            "category/Education",
            "category/Development",
        ] {
            for page in [1, 2] {
                let url = collection_url(collection, page, 24);
                assert!(url.contains(&format!("?page={page}&per_page=24")));
                if collection == "social-apps" {
                    assert!(url.contains("/Network/subcategories?"));
                    assert!(url.ends_with("subcategory=InstantMessaging"));
                } else {
                    assert!(url.contains(collection));
                }
            }
        }
    }

    #[test]
    fn one_search_card_for_flatpak_rpm_and_deb() {
        let mut search = CatalogSearch::new(vec![flathub_remote(Destination::User)], "VLC".into());
        let page = search
            .fill_page(1, |sources, query, page| {
                sources
                    .iter()
                    .map(|remote| {
                        if let Some(distro) = remote.distribution {
                            Ok(distro.search(query, page, PAGE_SIZE))
                        } else {
                            search_remote_list("org.videolan.VLC/x86_64/stable\tVLC", query, page)
                        }
                    })
                    .collect()
            })
            .unwrap();
        let hits = page
            .apps
            .iter()
            .filter(|(_, app)| app.id == "org.videolan.VLC")
            .collect::<Vec<_>>();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.flathub);
        assert_eq!(distributions::choices(&hits[0].1.id).len(), 2);
    }

    #[test]
    fn installed_apps_are_excluded_from_explore_but_match_searches() {
        let installed = BTreeSet::from(["org.example.Installed".to_owned()]);
        let remote = flathub_remote(Destination::User);
        let fetch = |_: &[Remote], _: &str, _: usize| {
            vec![search_remote_list(
                "org.example.Installed/x86_64/stable\tInstalled\norg.example.Other/x86_64/stable\tOther\n",
                "",
                1,
            )]
        };
        let mut explore = CatalogSearch::new(vec![remote.clone()], String::new());
        explore.exclude_installed(&installed);
        let results = explore.fill_page(1, fetch).unwrap();
        assert_eq!(results.apps.len(), 1);
        assert_eq!(results.apps[0].1.id, "org.example.Other");

        let mut search = CatalogSearch::new(vec![remote], "Installed".into());
        search.exclude_installed(&installed);
        let results = search.fill_page(1, fetch).unwrap();
        assert!(results
            .apps
            .iter()
            .any(|(_, app)| app.id == "org.example.Installed"));
    }

    #[test]
    fn a_full_trending_batch_does_not_wait_for_a_second_request() {
        let mut catalog =
            CatalogSearch::new(vec![flathub_remote(Destination::User)], String::new());
        let page = catalog
            .fill_page(1, |_, _, number| {
                assert_eq!(number, 1);
                let apps = (0..TRENDING_BATCH)
                    .map(|index| {
                        flathub_catalog_app(&json!({"app_id":format!("org.example.App{index}")}))
                            .unwrap()
                    })
                    .collect();
                vec![Ok(CatalogPage {
                    apps,
                    has_next: true,
                })]
            })
            .unwrap();
        assert_eq!(page.apps.len(), PAGE_SIZE + 1);
        assert!(page.has_next);
    }

    #[test]
    fn featured_app_does_not_leave_a_gap_in_the_grid() {
        let mut catalog = CatalogSearch::new(
            vec![
                flathub_remote(Destination::User),
                flathub_remote(Destination::System),
            ],
            String::new(),
        );
        let mut requests = Vec::new();
        let mut fetch = |remotes: &[Remote], _: &str, remote_page| {
            requests.push((remotes.len(), remote_page));
            let rows = (0..PAGE_SIZE)
                .map(|index| {
                    let id = format!("org.example.App{}", (remote_page - 1) * PAGE_SIZE + index);
                    format!("{id}/x86_64/stable\t{id}\n")
                })
                .collect::<String>();
            remotes
                .iter()
                .map(|remote| {
                    let mut result = search_remote_list(&rows, "", 1)?;
                    result.has_next = remote.destination == Destination::User && remote_page < 2;
                    Ok(result)
                })
                .collect()
        };

        let first = catalog.fill_page(1, &mut fetch).unwrap();
        let second = catalog.fill_page(2, &mut fetch).unwrap();
        let back = catalog.fill_page(1, &mut fetch).unwrap();
        assert_eq!(first.apps.len(), PAGE_SIZE + 1);
        assert!(first.has_next);
        assert_eq!(second.apps.len(), PAGE_SIZE - 1);
        assert!(!second.has_next);
        assert_eq!(back.apps.len(), first.apps.len());
        let ids = first
            .apps
            .iter()
            .chain(&second.apps)
            .map(|(_, app)| &app.id)
            .collect::<HashSet<_>>();
        assert_eq!(ids.len(), PAGE_SIZE * 2);
        assert_eq!(requests, [(2, 1), (1, 2)]);
    }

    #[test]
    fn appstream_details_match_the_selected_repo_branch() {
        let app = CatalogApp {
            id: "org.example.App".into(),
            name: "Example".into(),
            summary: String::new(),
            reference: "app/org.example.App/x86_64/stable".into(),
            icon: None,
        };
        let xml = r#"<components media_baseurl="https://example.org/media/">
          <component><id>org.example.App</id><bundle type="flatpak">app/org.example.App/x86_64/beta</bundle>
            <screenshots><screenshot><image width="752">beta.png</image></screenshot></screenshots>
          </component><component><id>org.example.App</id><bundle type="flatpak">app/org.example.App/x86_64/stable</bundle>
            <developer><name>Example team</name></developer><project_license>MIT</project_license>
            <description><p>A test &amp; example.</p><ul><li>First feature</li></ul></description>
            <releases><release version="2.0" type="development"/><release version="1.0">
               <description><p>First release</p></description>
            </release></releases>
            <screenshots><screenshot><caption>App window</caption><image width="752" height="376">stable.png</image>
                <image width="1600">https://example.net/big.png</image></screenshot></screenshots>
          </component></components>"#;
        let details = details_from_appstream(xml, &app).unwrap();
        assert_eq!(details.developer, "Example team");
        assert_eq!(details.license, "MIT");
        assert_eq!(details.description, "A test & example.\n\n• First feature");
        let release = &details.releases[0];
        assert_eq!(release.version, "1.0");
        assert_eq!(release.notes, "First release");
        let shots = details.screenshots;
        assert_eq!(shots.len(), 1);
        assert_eq!(shots[0].url, "https://example.org/media/stable.png");
        assert_eq!(shots[0].large_url, "https://example.net/big.png");
        assert_eq!(shots[0].aspect_ratio, Some(2.0));
        assert_eq!(shots[0].caption, "App window");
    }
}
